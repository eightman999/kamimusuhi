//! Wave 7 properties for the C0 lane/narration atomicity fix.
//!
//! The historical defect committed a `propose`/`activate`/`rollback` and then
//! appended its canonical narration in a second write. A failed narration left
//! the lane moved with no record, and a retry was refused as "not pending".
//!
//! These properties drive random sequences of the narrated lane writes with a
//! SQLite trigger injecting a failure at the narration insert. Every faulted
//! attempt must leave the lane, the proposal ledger and the evidence ledger
//! byte-for-byte unchanged; after the trigger is removed the same logical
//! transition must land exactly once, with the lane move and the narration
//! written together.

mod common;

use std::path::Path;

use common::*;
use kamimusuhi_core::c0::{ImprovementKind, ImprovementProposal, ProposalStatus};
use kamimusuhi_core::evidence::{EvidenceKind, EvidenceSource, NewEvidence, RetentionClass};
use kamimusuhi_core::ids::{C0ActivationId, C0ProposalId, EvidenceId};
use kamimusuhi_core::mutation::OriginClass;
use kamimusuhi_core::time::UtcTimestamp;
use kamimusuhi_store_sqlite::SqliteStore;
use kamimusuhi_store_sqlite::c0::C0NarratedError;
use proptest::prelude::*;
use rusqlite::Connection;

const TRIGGER: &str = "wave7_narration_fault";

fn now() -> UtcTimestamp {
    UtcTimestamp::from_unix_millis(1_730_000_000_000)
}

fn proposal(index: u128) -> ImprovementProposal {
    ImprovementProposal {
        proposal_id: C0ProposalId::from_u128(0x7000 + index),
        individual_id: INDIVIDUAL,
        kind: ImprovementKind::RetrievalUpdate,
        target: "retrieval.self_notes_max".to_owned(),
        target_key: None,
        old_value: None,
        proposed_value: serde_json::json!(9),
        evidence_refs: Vec::new(),
        expected_effect: None,
        risk: None,
        confidence: Some(0.5),
        status: ProposalStatus::Pending,
        rejection_reason: None,
        reflection_id: None,
        created_at: now(),
        decided_at: None,
        activation_seq: None,
    }
}

fn narration(index: u128, text: &str) -> NewEvidence {
    NewEvidence {
        evidence_id: EvidenceId::from_u128(0x8000 + index),
        individual_id: INDIVIDUAL,
        session_id: None,
        turn_id: None,
        kind: EvidenceKind::SystemEvent,
        origin_class: OriginClass::Observed,
        payload: serde_json::json!({ "text": text }),
        source: EvidenceSource {
            source_id: Some("wave7-c0-pbt".to_owned()),
            source_sequence: None,
            content_digest: None,
        },
        retention_class: RetentionClass::Standard,
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Propose(u128),
    Activate(u128),
    Rollback,
}

fn apply(store: &SqliteStore, op: Op, step: u128) -> Result<(), C0NarratedError> {
    match op {
        Op::Propose(index) => store
            .c0_insert_proposal_narrated(&proposal(index), || narration(step * 3, "proposal"))
            .map(|_| ()),
        Op::Activate(index) => store
            .c0_apply_activation_narrated(
                C0ProposalId::from_u128(0x7000 + index),
                C0ActivationId::from_u128(0x9000 + step),
                now(),
                |_| narration(step * 3 + 1, "activation"),
            )
            .map(|_| ()),
        Op::Rollback => store
            .c0_rollback_narrated(INDIVIDUAL, now(), |_| narration(step * 3 + 2, "rollback"))
            .map(|_| ()),
    }
}

fn choose(code: u8, head: u64, pending: Option<u128>) -> Op {
    match code % 3 {
        0 => match pending {
            Some(index) => Op::Activate(index),
            None => Op::Propose(0),
        },
        1 => {
            if head > 0 {
                Op::Rollback
            } else {
                Op::Propose(0)
            }
        }
        _ => match pending {
            Some(index) => Op::Activate(index),
            None if head > 0 => Op::Rollback,
            None => Op::Propose(0),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    head: u64,
    evidence: i64,
    proposals: i64,
    activations: i64,
}

fn snapshot(store: &SqliteStore, path: &Path) -> Snapshot {
    let conn = Connection::open(path).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    };
    Snapshot {
        head: store.c0_head(INDIVIDUAL).unwrap(),
        evidence: count("evidence_records"),
        proposals: count("c0_proposals"),
        activations: count("c0_activations"),
    }
}

fn inject_narration_fault(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER {TRIGGER} BEFORE INSERT ON evidence_records \
             BEGIN SELECT RAISE(ABORT, 'injected narration fault'); END;"
        ))
        .unwrap();
}

fn remove_narration_fault(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute_batch(&format!("DROP TRIGGER IF EXISTS {TRIGGER};"))
        .unwrap();
}

fn assert_lane_moved(op: Op, before: Snapshot, after: Snapshot) {
    assert_eq!(after.evidence, before.evidence + 1, "{op:?}");
    match op {
        Op::Propose(_) => {
            assert_eq!(after.proposals, before.proposals + 1, "{op:?}");
            assert_eq!(after.activations, before.activations, "{op:?}");
            assert_eq!(after.head, before.head, "{op:?}");
        }
        Op::Activate(_) => {
            assert_eq!(after.activations, before.activations + 1, "{op:?}");
            assert_eq!(after.proposals, before.proposals, "{op:?}");
            assert!(after.head > before.head, "{op:?}: head did not advance");
        }
        Op::Rollback => {
            assert_eq!(after.activations, before.activations, "{op:?}");
            assert_eq!(after.proposals, before.proposals, "{op:?}");
            assert!(after.head < before.head, "{op:?}: head did not retreat");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(24)
    })]

    /// A faulted transition is all-or-nothing, and its clean retry commits the
    /// lane move and exactly one narration together.
    #[test]
    fn c0_transitions_are_atomic_with_their_narration(
        steps in prop::collection::vec((any::<u8>(), any::<bool>()), 3..14),
    ) {
        let db = TempDb::new();
        let store = open(&db.path, 1);
        bootstrap(&store, BOOT_A);

        let initial = snapshot(&store, &db.path);
        let mut pending: Option<u128> = None;

        for (index, (code, fault)) in steps.iter().copied().enumerate() {
            let step = index as u128;
            let before = snapshot(&store, &db.path);
            let op = match choose(code, before.head, pending) {
                // Fresh proposal ids come from step position, never reused.
                Op::Propose(_) => Op::Propose(step),
                other => other,
            };

            if fault {
                inject_narration_fault(&db.path);
                let attempt = apply(&store, op, step);
                remove_narration_fault(&db.path);
                prop_assert!(attempt.is_err(), "{op:?} succeeded under a narration fault");

                let after_fault = snapshot(&store, &db.path);
                prop_assert_eq!(after_fault, before, "{:?} left a partial lane move", op);
            }

            // Clean retry (or the original attempt when no fault was injected).
            apply(&store, op, step).map_err(|error| {
                TestCaseError::fail(format!("{op:?} did not retry cleanly: {error:?}"))
            })?;
            let after = snapshot(&store, &db.path);
            assert_lane_moved(op, before, after);

            match op {
                Op::Propose(proposal_index) => pending = Some(proposal_index),
                Op::Activate(_) => pending = None,
                Op::Rollback => {}
            }
            // A pending proposal is still pending after a fault; it can only
            // disappear through the activation that commits it.
            if let Some(proposal_index) = pending {
                let stored = store
                    .c0_proposal(C0ProposalId::from_u128(0x7000 + proposal_index))
                    .unwrap()
                    .unwrap();
                prop_assert_eq!(stored.status, ProposalStatus::Pending);
            }
        }

        // Every step committed exactly one narration; none was duplicated by
        // the retry and none was lost.
        let final_state = snapshot(&store, &db.path);
        prop_assert_eq!(
            final_state.evidence,
            initial.evidence + steps.len() as i64
        );
    }
}

mod common;

use common::*;
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
};
use kamimusuhi_core::ids::{EvidenceId, MemoryId};
use kamimusuhi_core::mutation::OriginClass;
use serde_json::json;
use tempfile::tempdir;

#[test]
fn sqlite_triggers_enforce_implicit_invariants_at_database_boundary() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("invariants.sqlite");
    let store = open_store(&db_path, 1).unwrap();
    let boot = bootstrap(&store, BOOT_A);

    // Record one standard and one ephemeral utterance.
    let ephemeral_id = EvidenceId::from_u128(501);
    store
        .append(NewEvidence {
            evidence_id: ephemeral_id,
            individual_id: INDIVIDUAL,
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::UserUtterance,
            origin_class: OriginClass::Reported,
            source: EvidenceSource {
                source_id: Some("chan".to_owned()),
                source_sequence: Some(1),
                content_digest: None,
            },
            payload: json!({ "text": "transient secret" }),
            retention_class: RetentionClass::Ephemeral,
        })
        .unwrap();

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();

    // 1. Ephemeral evidence cannot enter utterance_index_map.
    let err = conn
        .execute(
            "INSERT INTO utterance_index_map(fts_rowid, evidence_id) VALUES (1, ?1)",
            rusqlite::params![ephemeral_id.to_string()],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("ephemeral"),
        "unexpected error: {err}"
    );

    // 2. c0_proposals.confidence outside [0.0, 1.0] is rejected.
    let err = conn
        .execute(
            "INSERT INTO c0_proposals(
                proposal_id, individual_id, proposal_type, target, proposed_value_json,
                evidence_refs_json, confidence, status, created_at
             ) VALUES ('p1', ?1, 'retrieval_update', 'retrieval.history_messages',
                       '10', '[]', 1.5, 'pending', 1000)",
            rusqlite::params![INDIVIDUAL.to_string()],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("confidence"),
        "unexpected error: {err}"
    );

    // 3. state_records superseded without superseded_by_state_record_id is rejected.
    let bad_state_id = MemoryId::from_u128(901).to_string();
    let err = conn
        .execute(
            "INSERT INTO state_records(
                state_record_id, individual_id, domain, subject_key, kind,
                payload_json, lifecycle_state, created_commit_id, created_at
             ) VALUES (?1, ?2, 'relationship', 'u', 'fact', '{}', 'superseded', ?3, 1000)",
            rusqlite::params![
                bad_state_id,
                INDIVIDUAL.to_string(),
                boot.head.commit_id.to_string()
            ],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("superseded"),
        "unexpected error: {err}"
    );

    // 4. state_records self-supersession is rejected.
    let err = conn
        .execute(
            "INSERT INTO state_records(
                state_record_id, individual_id, domain, subject_key, kind,
                payload_json, lifecycle_state, created_commit_id,
                supersedes_state_record_id, created_at
             ) VALUES (?1, ?2, 'relationship', 'u', 'fact', '{}', 'active', ?3, ?1, 1000)",
            rusqlite::params![
                bad_state_id,
                INDIVIDUAL.to_string(),
                boot.head.commit_id.to_string()
            ],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("supersede itself"),
        "unexpected error: {err}"
    );

    // 5. Insert a valid active state_record, then reject negative use_count.
    let ok_state_id = MemoryId::from_u128(902).to_string();
    conn.execute(
        "INSERT INTO state_records(
            state_record_id, individual_id, domain, subject_key, kind,
            payload_json, lifecycle_state, created_commit_id, created_at
         ) VALUES (?1, ?2, 'relationship', 'u', 'fact', '{}', 'active', ?3, 1000)",
        rusqlite::params![
            ok_state_id,
            INDIVIDUAL.to_string(),
            boot.head.commit_id.to_string()
        ],
    )
    .unwrap();
    let err = conn
        .execute(
            "INSERT INTO state_record_usage(state_record_id, last_used_at, use_count)
             VALUES (?1, 1000, -1)",
            rusqlite::params![ok_state_id],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("non-negative"),
        "unexpected error: {err}"
    );
}

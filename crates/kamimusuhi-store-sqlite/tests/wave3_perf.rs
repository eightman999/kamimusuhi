mod common;

use std::time::Instant;

use common::*;
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceLookup, EvidenceRelation, EvidenceSource, NewEvidence, NewEvidenceLink,
    RetentionClass,
};
use kamimusuhi_core::ids::EvidenceId;
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository};
use kamimusuhi_core::mutation::OriginClass;
use serde_json::json;
use tempfile::tempdir;

#[test]
fn wave3_facts_and_recent_conversation_stay_fast_at_scale() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("wave3_perf.sqlite");
    let store = open_store(&db_path, 1).unwrap();
    bootstrap(&store, BOOT_A);

    // Seed 2,000 evidence records + 1,000 derivation links directly to test scale
    // without spending seconds in 2,000 separate WAL fsync commits.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    let ind_str = INDIVIDUAL.to_string();
    let big_payload = json!({ "text": "x".repeat(2048), "blob": [1, 2, 3, 4] }).to_string();

    for i in 1u128..=2_000 {
        let eid = EvidenceId::from_u128(10_000 + i).to_string();
        let source = if i > 1_980 {
            "target-subject"
        } else {
            "other-subject"
        };
        tx.execute(
            "INSERT INTO evidence_records(
                evidence_id, individual_id, session_id, turn_id, kind,
                origin_class, source_id, payload_json, retention_class, created_at
             ) VALUES (?1, ?2, NULL, NULL, 'user_utterance', 'reported', ?3, ?4, 'standard', ?5)",
            rusqlite::params![
                eid,
                ind_str,
                source,
                big_payload,
                1_700_000_000_000i64 + i as i64
            ],
        )
        .unwrap();
    }
    for i in 1u128..=1_000 {
        let from = EvidenceId::from_u128(11_000 + i).to_string();
        let to = EvidenceId::from_u128(10_000 + i).to_string();
        tx.execute(
            "INSERT INTO evidence_links(from_evidence_id, to_evidence_id, relation, created_at)
             VALUES (?1, ?2, 'derived_from', 1700000000000)",
            rusqlite::params![from, to],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    drop(conn);

    // Add one correction on root #10_001 via the real API
    let root_id = EvidenceId::from_u128(10_001);
    let derived_id = EvidenceId::from_u128(11_001);
    let correction_id = EvidenceId::from_u128(99_999);
    store
        .append_with_links(
            NewEvidence {
                evidence_id: correction_id,
                individual_id: INDIVIDUAL,
                session_id: None,
                turn_id: None,
                kind: EvidenceKind::UserUtterance,
                origin_class: OriginClass::Reported,
                source: EvidenceSource {
                    source_id: Some("target-subject".to_owned()),
                    source_sequence: Some(1),
                    content_digest: None,
                },
                payload: json!({ "text": "actually corrected" }),
                retention_class: RetentionClass::Standard,
            },
            &[NewEvidenceLink {
                from_evidence_id: correction_id,
                to_evidence_id: root_id,
                relation: EvidenceRelation::Corrects,
            }],
        )
        .unwrap();

    // Benchmark 100 calls to `facts` for 8 ids (simulating recall loop)
    let query_ids: Vec<EvidenceId> = (1u128..=8)
        .map(|i| EvidenceId::from_u128(11_000 + i))
        .collect();
    let t0 = Instant::now();
    for _ in 0..100 {
        let snap = store.facts(&query_ids).unwrap();
        assert_eq!(snap.facts().len(), 8);
        assert!(snap.get(derived_id).unwrap().is_corrected);
        assert!(
            !snap
                .get(EvidenceId::from_u128(11_002))
                .unwrap()
                .is_corrected
        );
    }
    let facts_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Benchmark 100 calls to `recent_conversation`
    let t1 = Instant::now();
    for _ in 0..100 {
        let recent = store
            .recent_conversation(INDIVIDUAL, "target-subject", 10)
            .unwrap();
        assert_eq!(recent.len(), 10);
    }
    let recent_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let retrieved = store
        .retrieve(&MemoryQuery {
            individual_id: INDIVIDUAL,
            domain: None,
            subject_key: None,
            include_non_current: false,
            limit: Some(50),
        })
        .unwrap();
    assert!(retrieved.is_empty());

    eprintln!(
        "wave3_perf (2,000 evidence + 1,000 links): 100x facts(8) = {facts_ms:.2} ms ({:.3} ms/call), 100x recent_conversation = {recent_ms:.2} ms ({:.3} ms/call)",
        facts_ms / 100.0,
        recent_ms / 100.0
    );
    assert!(
        facts_ms < 500.0,
        "100x facts(8) took too long: {facts_ms:.2} ms"
    );
    assert!(
        recent_ms < 500.0,
        "100x recent_conversation took too long: {recent_ms:.2} ms"
    );
}

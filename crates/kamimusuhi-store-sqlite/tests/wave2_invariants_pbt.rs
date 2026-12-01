//! Wave 2 safety-net properties for the SQLite store.
//!
//! * Evidence payloads holding arbitrary finite f32/f64 values read back
//!   bit-for-bit, before and after a reopen.
//! * `MemoryUsage::mark_used` counts each distinct id once per call, handles
//!   batches past one statement's worth of ids, and persists across reopen.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use common::*;
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
};
use kamimusuhi_core::ids::{EvidenceId, MemoryId};
use kamimusuhi_core::memory::{MemoryUsage, RecordUsage};
use kamimusuhi_core::mutation::OriginClass;
use kamimusuhi_core::time::UtcTimestamp;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use rusqlite::params;
use serde_json::Value;

/// Rows seeded for the usage property: above the 500-id statement batch, so
/// a full read or write spans more than one chunk.
const SEEDED: usize = 650;

fn finite_f32() -> impl Strategy<Value = f32> {
    any::<f32>().prop_filter("finite", |f| f.is_finite())
}

fn finite_f64() -> impl Strategy<Value = f64> {
    any::<f64>().prop_filter("finite", |f| f.is_finite())
}

fn json_leaf() -> BoxedStrategy<Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        // f32 values are promoted to f64 on the way in; the readback must
        // match that promoted value bit-for-bit.
        finite_f32().prop_map(Value::from),
        finite_f64().prop_map(Value::from),
        ".{0,8}".prop_map(Value::String),
    ]
    .boxed()
}

/// Nested JSON with finite floats at every depth.
fn json_payload() -> BoxedStrategy<Value> {
    json_leaf()
        .prop_recursive(4, 48, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
                prop::collection::btree_map("[a-z_]{1,8}", inner, 0..5).prop_map(
                    |map: BTreeMap<String, Value>| Value::Object(map.into_iter().collect())
                ),
            ]
        })
        .boxed()
}

/// Equal values, with every float compared by its exact bit pattern. Plain
/// `Value` equality would accept `0.0 == -0.0`, which is too weak here.
fn assert_bit_exact(expected: &Value, actual: &Value) -> Result<(), TestCaseError> {
    match (expected, actual) {
        (Value::Number(e), Value::Number(a)) if e.is_f64() => {
            prop_assert!(a.is_f64(), "float came back as {a}");
            prop_assert_eq!(
                e.as_f64().map(f64::to_bits),
                a.as_f64().map(f64::to_bits),
                "float bits changed"
            );
        }
        (Value::Array(e), Value::Array(a)) => {
            prop_assert_eq!(e.len(), a.len());
            for (x, y) in e.iter().zip(a) {
                assert_bit_exact(x, y)?;
            }
        }
        (Value::Object(e), Value::Object(a)) => {
            prop_assert_eq!(e.len(), a.len());
            for (key, x) in e {
                let y = a
                    .get(key)
                    .ok_or_else(|| TestCaseError::fail(format!("missing key {key}")))?;
                assert_bit_exact(x, y)?;
            }
        }
        _ => prop_assert_eq!(expected, actual),
    }
    Ok(())
}

fn payload_evidence(evidence_id: EvidenceId, payload: Value) -> NewEvidence {
    NewEvidence {
        evidence_id,
        individual_id: INDIVIDUAL,
        session_id: Some(SESSION),
        turn_id: Some(TURN),
        kind: EvidenceKind::AgentUtterance,
        origin_class: OriginClass::Observed,
        payload,
        source: EvidenceSource {
            source_id: Some("pbt-channel".to_owned()),
            source_sequence: Some(1),
            content_digest: None,
        },
        retention_class: RetentionClass::Standard,
    }
}

/// Insert `SEEDED` active episodic state records through a raw connection
/// so usage rows have valid foreign-key targets. Test-only seeding.
fn seed_state_records(path: &Path) -> Vec<MemoryId> {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    let tx = conn.transaction().unwrap();
    let ids: Vec<MemoryId> = (0..SEEDED)
        .map(|i| {
            let id = MemoryId::from_u128(0x5EED_0000 + i as u128);
            tx.execute(
                "INSERT INTO state_records (state_record_id, individual_id, domain, subject_key,
                     kind, payload_json, lifecycle_state, created_commit_id,
                     supersedes_state_record_id, superseded_by_state_record_id, created_at)
                 VALUES (?1, ?2, 'episodic', NULL, 'episode', '{}', 'active', ?3, NULL, NULL, 0)",
                params![
                    id.to_string(),
                    INDIVIDUAL.to_string(),
                    ROOT_COMMIT.to_string()
                ],
            )
            .unwrap();
            id
        })
        .collect();
    tx.commit().unwrap();
    ids
}

/// Create the individual, then seed the state records on the same file.
fn fresh_db_with_records(db: &TempDb) -> Vec<MemoryId> {
    {
        let store = open(&db.path, 1);
        bootstrap(&store, BOOT_A);
    }
    seed_state_records(&db.path)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any finite nested JSON payload, including f32 values promoted to f64,
    /// comes back bit-exact from the same handle and after a reopen.
    #[test]
    fn evidence_float_roundtrip_is_bit_exact(payload in json_payload()) {
        let db = TempDb::new();
        let evidence_id = EvidenceId::from_u128(0xF1);
        {
            let store = open(&db.path, 1);
            bootstrap(&store, BOOT_A);
            let stored = store
                .append(payload_evidence(evidence_id, payload.clone()))
                .unwrap();
            assert_bit_exact(&payload, &stored.payload)?;
        }
        let store = open(&db.path, 2);
        let fetched = store
            .get(evidence_id)
            .unwrap()
            .expect("appended evidence must persist");
        assert_bit_exact(&payload, &fetched.payload)?;
    }

    /// A call counts each distinct id once, even when it repeats it. Batches
    /// past one statement's worth of ids all apply. The usage survives a
    /// reopen and reads back exactly, in request order.
    #[test]
    fn mark_used_dedups_chunks_and_persists(
        duplicates in prop::collection::vec(0usize..SEEDED, 0..200),
        second in prop::collection::vec(0usize..SEEDED, 0..300),
    ) {
        let db = TempDb::new();
        let ids = fresh_db_with_records(&db);
        let t1 = UtcTimestamp::from_unix_millis(1_000);
        let t2 = UtcTimestamp::from_unix_millis(2_000);

        let first_call: Vec<MemoryId> = ids
            .iter()
            .copied()
            .chain(duplicates.iter().map(|&i| ids[i]))
            .collect();
        let touched_again: BTreeSet<usize> = second.iter().copied().collect();

        let mut expected: HashMap<MemoryId, RecordUsage> = ids
            .iter()
            .map(|id| (*id, RecordUsage { last_used_at: t1, use_count: 1 }))
            .collect();
        for &i in &touched_again {
            let entry = expected.get_mut(&ids[i]).expect("seeded");
            entry.use_count += 1;
            entry.last_used_at = t2;
        }

        let check = |store: &kamimusuhi_store_sqlite::SqliteStore| -> Result<(), TestCaseError> {
            let got = store.usages(&ids);
            prop_assert_eq!(got.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ids.clone());
            for (id, usage) in &got {
                prop_assert_eq!(Some(usage), expected.get(id));
            }
            Ok(())
        };

        {
            let store = open(&db.path, 2);
            store.mark_used(&first_call, t1);
            let second_call: Vec<MemoryId> = second.iter().map(|&i| ids[i]).collect();
            store.mark_used(&second_call, t2);
            check(&store)?;
            // A repeated request reads back once per distinct id, in order.
            let doubled: Vec<MemoryId> = ids.iter().copied().chain(ids.iter().copied()).collect();
            prop_assert_eq!(store.usages(&doubled).len(), SEEDED);
        }

        let store = open(&db.path, 3);
        check(&store)?;
        for id in &ids {
            let single = store.usage(id);
            prop_assert_eq!(single.as_ref(), expected.get(id));
        }

        let conn = rusqlite::Connection::open(&db.path).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM state_record_usage", [], |r| r.get(0))
            .unwrap();
        prop_assert_eq!(rows as usize, SEEDED);
    }
}

/// A negative stored `use_count` (corrupt or hand-edited) reads as zero. It
/// must not wrap to `u32::MAX`.
#[test]
fn negative_stored_use_count_reads_as_zero() {
    let db = TempDb::new();
    let ids = fresh_db_with_records(&db);
    {
        let store = open(&db.path, 2);
        store.mark_used(&ids[..2], UtcTimestamp::from_unix_millis(5));
    }
    {
        let conn = rusqlite::Connection::open(&db.path).unwrap();
        // Simulate a legacy/corrupt DB written before the DB-level trigger existed.
        conn.execute(
            "DROP TRIGGER IF EXISTS trg_state_record_usage_non_negative_update",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE state_record_usage SET use_count = -7 WHERE state_record_id = ?1",
            params![ids[0].to_string()],
        )
        .unwrap();
    }
    let store = open(&db.path, 3);
    assert_eq!(store.usage(&ids[0]).unwrap().use_count, 0);
    let got = store.usages(&ids[..2]);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].1.use_count, 0);
    assert_eq!(got[1].1.use_count, 1);
}

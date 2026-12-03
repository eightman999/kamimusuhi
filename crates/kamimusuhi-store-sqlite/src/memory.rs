//! Durable derived state on SQLite (plan §6.3).
//!
//! Reads are plain indexed lookups: no model call is involved, so a restarted
//! runtime answers from disk alone. Writes are not here — a state record only
//! ever comes into being inside the activation transaction, which is what
//! keeps durable memory behind the Continuity Kernel.

use std::str::FromStr;

use kamimusuhi_core::belief::{DerivationEdge, DerivationProvenance, DerivationRule};
use kamimusuhi_core::continuity::ContinuityError;
use kamimusuhi_core::evidence::EvidenceSnapshot;
use kamimusuhi_core::ids::{CommitId, EvidenceId, IndividualId, MemoryId};
use kamimusuhi_core::memory::{
    AttributedMemory, LifecycleState, MemoryError, MemoryQuery, MemoryRepository, MemoryUsage,
    RecordUsage, StateLookup, StateRecord, StateRecordFacts,
};
use kamimusuhi_core::mutation::{MutationDomain, MutationOperation};
use kamimusuhi_core::time::UtcTimestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::evidence::facts_in;
use crate::store::SqliteStore;

fn corrupt(detail: impl Into<String>) -> MemoryError {
    MemoryError::Corrupt {
        detail: detail.into(),
    }
}

fn map_sqlite(error: rusqlite::Error) -> MemoryError {
    match &error {
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            MemoryError::Contended {
                detail: error.to_string(),
            }
        }
        _ => MemoryError::Backend {
            message: error.to_string(),
        },
    }
}

fn parse<T: FromStr>(field: &str, text: &str) -> Result<T, MemoryError>
where
    T::Err: std::fmt::Display,
{
    text.parse::<T>()
        .map_err(|e| corrupt(format!("column {field} holds {text:?}: {e}")))
}

fn parse_opt<T: FromStr>(field: &str, text: Option<String>) -> Result<Option<T>, MemoryError>
where
    T::Err: std::fmt::Display,
{
    text.map(|t| parse(field, &t)).transpose()
}

const STATE_COLUMNS: &str = "state_record_id, individual_id, domain, subject_key, kind, \
     payload_json, lifecycle_state, created_commit_id, supersedes_state_record_id, \
     superseded_by_state_record_id, created_at";

type StateRow = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

fn read_state_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StateRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
    ))
}

fn evidence_refs_of(
    conn: &Connection,
    state_record_id: MemoryId,
) -> Result<Vec<EvidenceId>, MemoryError> {
    let mut stmt = conn
        .prepare(
            "SELECT evidence_id FROM state_record_evidence
             WHERE state_record_id = ?1 ORDER BY evidence_id",
        )
        .map_err(map_sqlite)?;
    let rows = stmt
        .query_map(params![state_record_id.to_string()], |r| {
            r.get::<_, String>(0)
        })
        .map_err(map_sqlite)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sqlite)?;
    rows.iter()
        .map(|id| parse("state_record_evidence.evidence_id", id))
        .collect()
}

fn evidence_refs_batch(
    conn: &Connection,
    state_record_ids: &[MemoryId],
) -> Result<std::collections::HashMap<MemoryId, Vec<EvidenceId>>, MemoryError> {
    let mut map: std::collections::HashMap<MemoryId, Vec<EvidenceId>> =
        std::collections::HashMap::with_capacity(state_record_ids.len());
    for chunk in state_record_ids.chunks(USAGE_BATCH) {
        let sql = format!(
            "SELECT state_record_id, evidence_id FROM state_record_evidence
             WHERE state_record_id IN ({})
             ORDER BY state_record_id, evidence_id",
            placeholders(chunk.len())
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sqlite)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let params: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(params.as_slice(), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        for (raw_sid, raw_eid) in rows {
            let sid: MemoryId = parse("state_record_evidence.state_record_id", &raw_sid)?;
            let eid: EvidenceId = parse("state_record_evidence.evidence_id", &raw_eid)?;
            map.entry(sid).or_default().push(eid);
        }
    }
    Ok(map)
}

fn build_state_with_refs(
    row: StateRow,
    evidence_refs: Vec<EvidenceId>,
) -> Result<StateRecord, MemoryError> {
    let (
        state_record_id,
        individual_id,
        domain,
        subject_key,
        kind,
        payload,
        lifecycle_state,
        created_commit_id,
        supersedes,
        superseded_by,
        created_at,
    ) = row;
    let state_record_id: MemoryId = parse("state_records.state_record_id", &state_record_id)?;
    Ok(StateRecord {
        state_record_id,
        individual_id: parse("state_records.individual_id", &individual_id)?,
        domain: parse::<MutationDomain>("state_records.domain", &domain)?,
        subject_key,
        kind,
        payload: serde_json::from_str(&payload)
            .map_err(|e| corrupt(format!("state payload is not JSON: {e}")))?,
        lifecycle_state: parse::<LifecycleState>(
            "state_records.lifecycle_state",
            &lifecycle_state,
        )?,
        created_commit_id: parse("state_records.created_commit_id", &created_commit_id)?,
        supersedes_state_record_id: parse_opt(
            "state_records.supersedes_state_record_id",
            supersedes,
        )?,
        superseded_by_state_record_id: parse_opt(
            "state_records.superseded_by_state_record_id",
            superseded_by,
        )?,
        evidence_refs,
        created_at: UtcTimestamp::from_unix_millis(created_at),
    })
}

fn build_state(conn: &Connection, row: StateRow) -> Result<StateRecord, MemoryError> {
    let state_record_id: MemoryId = parse("state_records.state_record_id", &row.0)?;
    let refs = evidence_refs_of(conn, state_record_id)?;
    build_state_with_refs(row, refs)
}

fn get_state_in(
    conn: &Connection,
    state_record_id: MemoryId,
) -> Result<Option<StateRecord>, MemoryError> {
    let row = conn
        .query_row(
            &format!("SELECT {STATE_COLUMNS} FROM state_records WHERE state_record_id = ?1"),
            params![state_record_id.to_string()],
            read_state_row,
        )
        .optional()
        .map_err(map_sqlite)?;
    row.map(|row| build_state(conn, row)).transpose()
}

impl StateLookup for SqliteStore {
    fn state_facts(
        &self,
        state_record_id: MemoryId,
    ) -> Result<Option<StateRecordFacts>, MemoryError> {
        let conn = self.conn().map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;
        state_facts_in(&conn, state_record_id)
    }
}

pub(crate) fn state_facts_in(
    conn: &Connection,
    state_record_id: MemoryId,
) -> Result<Option<StateRecordFacts>, MemoryError> {
    let row: Option<(String, String, Option<String>, String)> = conn
        .query_row(
            "SELECT individual_id, domain, subject_key, lifecycle_state
             FROM state_records WHERE state_record_id = ?1",
            params![state_record_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(map_sqlite)?;
    row.map(|(individual_id, domain, subject_key, lifecycle_state)| {
        Ok(StateRecordFacts {
            state_record_id,
            individual_id: parse("state_records.individual_id", &individual_id)?,
            domain: parse::<MutationDomain>("state_records.domain", &domain)?,
            subject_key,
            lifecycle_state: parse::<LifecycleState>(
                "state_records.lifecycle_state",
                &lifecycle_state,
            )?,
        })
    })
    .transpose()
}

impl MemoryRepository for SqliteStore {
    fn retrieve(&self, query: &MemoryQuery) -> Result<Vec<AttributedMemory>, MemoryError> {
        if query.individual_id.is_nil() {
            return Err(MemoryError::Invalid {
                reason: "query has a nil individual_id".to_owned(),
            });
        }
        let conn = self.conn().map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;

        let mut sql = format!("SELECT {STATE_COLUMNS} FROM state_records WHERE individual_id = ?1");
        let mut args: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(query.individual_id.to_string())];
        if !query.include_non_current {
            sql.push_str(" AND lifecycle_state = 'active'");
        }
        if let Some(domain) = query.domain {
            args.push(Box::new(domain.as_str().to_owned()));
            sql.push_str(&format!(" AND domain = ?{}", args.len()));
        }
        if let Some(subject_key) = &query.subject_key {
            args.push(Box::new(subject_key.clone()));
            sql.push_str(&format!(" AND subject_key = ?{}", args.len()));
        }
        sql.push_str(" ORDER BY created_at DESC, state_record_id DESC");
        if let Some(limit) = query.limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        let mut stmt = conn.prepare(&sql).map_err(map_sqlite)?;
        let params: Vec<&dyn rusqlite::ToSql> = args.iter().map(AsRef::as_ref).collect();
        let rows = stmt
            .query_map(params.as_slice(), read_state_row)
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;

        let record_ids: Vec<MemoryId> = rows
            .iter()
            .map(|r| parse("state_records.state_record_id", &r.0))
            .collect::<Result<Vec<_>, _>>()?;
        let mut refs_map = evidence_refs_batch(&conn, &record_ids)?;
        let mut records = Vec::with_capacity(rows.len());
        let mut all_evidence_ids = Vec::new();
        for (row, id) in rows.into_iter().zip(record_ids) {
            let refs = refs_map.remove(&id).unwrap_or_default();
            all_evidence_ids.extend(refs.iter().copied());
            records.push(build_state_with_refs(row, refs)?);
        }
        let snapshot = facts_in(&conn, &all_evidence_ids).map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;
        Ok(records
            .into_iter()
            .map(|record| attribute(record, &snapshot))
            .collect())
    }

    fn get_state_record(
        &self,
        state_record_id: MemoryId,
    ) -> Result<Option<StateRecord>, MemoryError> {
        let conn = self.conn().map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;
        get_state_in(&conn, state_record_id)
    }

    /// Batched `IN (...)` queries instead of per-id loops.
    /// Results follow the requested id order; absent ids are skipped.
    fn get_state_records(&self, ids: &[MemoryId]) -> Vec<StateRecord> {
        if ids.is_empty() {
            return Vec::new();
        }
        let Ok(conn) = self.conn() else {
            return Vec::new();
        };
        let mut raw_rows = Vec::new();
        let mut parsed_ids = Vec::new();
        for chunk in ids.chunks(USAGE_BATCH) {
            let Ok(mut stmt) = conn.prepare(&format!(
                "SELECT {STATE_COLUMNS} FROM state_records WHERE state_record_id IN ({})",
                placeholders(chunk.len())
            )) else {
                continue;
            };
            let id_args: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let params: Vec<&dyn rusqlite::ToSql> =
                id_args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
            let Ok(rows) = stmt.query_map(params.as_slice(), read_state_row) else {
                continue;
            };
            for row in rows.flatten() {
                if let Ok(id) = parse::<MemoryId>("state_records.state_record_id", &row.0) {
                    parsed_ids.push(id);
                    raw_rows.push((id, row));
                }
            }
        }
        let mut refs_map = evidence_refs_batch(&conn, &parsed_ids).unwrap_or_default();
        let mut found = std::collections::HashMap::with_capacity(raw_rows.len());
        for (id, row) in raw_rows {
            let refs = refs_map.remove(&id).unwrap_or_default();
            if let Ok(record) = build_state_with_refs(row, refs) {
                found.insert(record.state_record_id, record);
            }
        }
        ids.iter().filter_map(|id| found.get(id).cloned()).collect()
    }
}

fn placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Usage bookkeeping lives in `state_record_usage`, a side table — never on
/// the canonical `state_records` row (`kamimusuhi_core::memory::MemoryUsage`).
/// These operations are deliberately infallible at the signature level:
/// recall must fail soft, so a store error reads as "no usage recorded".
/// Ids per SQLite statement for usage reads and writes. Far below
/// `SQLITE_MAX_VARIABLE_NUMBER` (historically 999), so a large slice is
/// split instead of failing as a whole.
const USAGE_BATCH: usize = 500;

/// Distinct ids in first-seen order. A repeated id counts once per call.
fn distinct_ids(ids: &[MemoryId]) -> Vec<MemoryId> {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    ids.iter().copied().filter(|id| seen.insert(*id)).collect()
}

/// A stored `use_count` as the public `u32`. A negative value is never
/// valid bookkeeping and reads as zero; it must not wrap to `u32::MAX`.
fn clamp_use_count(raw: i64) -> u32 {
    u32::try_from(raw.max(0)).unwrap_or(u32::MAX)
}

/// The usage upsert for one batch: `ids` followed by the shared timestamp.
fn mark_used_batch(
    tx: &Transaction<'_>,
    ids: &[MemoryId],
    now: UtcTimestamp,
) -> Result<(), rusqlite::Error> {
    let now_index = ids.len() + 1;
    let mut sql = String::from(
        "INSERT INTO state_record_usage(state_record_id, last_used_at, use_count) VALUES ",
    );
    for i in 1..=ids.len() {
        if i > 1 {
            sql.push(',');
        }
        sql.push_str(&format!("(?{i}, ?{now_index}, 1)"));
    }
    sql.push_str(
        " ON CONFLICT(state_record_id) DO UPDATE SET
         use_count = use_count + 1, last_used_at = excluded.last_used_at",
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = ids
        .iter()
        .map(|id| Box::new(id.to_string()) as Box<dyn rusqlite::ToSql>)
        .collect();
    args.push(Box::new(now.unix_millis()));
    let params: Vec<&dyn rusqlite::ToSql> = args.iter().map(AsRef::as_ref).collect();
    tx.execute(&sql, params.as_slice()).map(|_| ())
}

/// Usage rows for one batch, merged into `found`.
fn read_usage_batch(
    conn: &Connection,
    ids: &[MemoryId],
    found: &mut std::collections::HashMap<MemoryId, RecordUsage>,
) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT state_record_id, last_used_at, use_count FROM state_record_usage
         WHERE state_record_id IN ({})",
        placeholders(ids.len())
    ))?;
    let id_args: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let params: Vec<&dyn rusqlite::ToSql> =
        id_args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
    let rows = stmt.query_map(params.as_slice(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (raw_id, last_used_at, use_count) = row?;
        let Ok(id) = raw_id.parse::<MemoryId>() else {
            continue;
        };
        found.insert(
            id,
            RecordUsage {
                last_used_at: UtcTimestamp::from_unix_millis(last_used_at),
                use_count: clamp_use_count(use_count),
            },
        );
    }
    Ok(())
}

impl MemoryUsage for SqliteStore {
    /// Every distinct listed id gets `use_count + 1` and
    /// `last_used_at = now`, whether the row exists yet or not. Batches run
    /// in one transaction, so the call is all-or-nothing: a store error
    /// records nothing, as it always has.
    fn mark_used(&self, ids: &[MemoryId], now: UtcTimestamp) {
        let ids = distinct_ids(ids);
        if ids.is_empty() {
            return;
        }
        let Ok(mut conn) = self.conn() else {
            return;
        };
        let Ok(tx) = conn.transaction() else {
            return;
        };
        for batch in ids.chunks(USAGE_BATCH) {
            if mark_used_batch(&tx, batch, now).is_err() {
                // Dropping `tx` rolls the whole call back.
                return;
            }
        }
        let _ = tx.commit();
    }

    fn usage(&self, id: &MemoryId) -> Option<RecordUsage> {
        let conn = self.conn().ok()?;
        conn.query_row(
            "SELECT last_used_at, use_count FROM state_record_usage
             WHERE state_record_id = ?1",
            params![id.to_string()],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
        .map(|(last_used_at, use_count)| RecordUsage {
            last_used_at: UtcTimestamp::from_unix_millis(last_used_at),
            use_count: clamp_use_count(use_count),
        })
    }

    /// Batched reads. A batch that fails contributes nothing, which reads
    /// as "no usage recorded" for its ids: the same fail-soft contract as
    /// [`Self::usage`]. Output follows the first occurrence of each id.
    fn usages(&self, ids: &[MemoryId]) -> Vec<(MemoryId, RecordUsage)> {
        let ids = distinct_ids(ids);
        if ids.is_empty() {
            return Vec::new();
        }
        let Ok(conn) = self.conn() else {
            return Vec::new();
        };
        let mut found = std::collections::HashMap::new();
        for batch in ids.chunks(USAGE_BATCH) {
            let mut batch_found = std::collections::HashMap::new();
            if read_usage_batch(&conn, batch, &mut batch_found).is_ok() {
                found.extend(batch_found);
            }
        }
        // Same ordering rule as `get_state_records`: follow the request.
        ids.iter()
            .filter_map(|id| found.get(id).map(|usage| (*id, usage.clone())))
            .collect()
    }
}

/// Attach independent-support attribution to a record.
///
/// The count is distinct *root* evidence, so three summaries of one
/// conversation contribute one, not three (test T07).
fn attribute(record: StateRecord, snapshot: &EvidenceSnapshot) -> AttributedMemory {
    let root_evidence: Vec<EvidenceId> = snapshot.independent_support().into_iter().collect();
    AttributedMemory {
        independent_evidence_count: root_evidence.len(),
        root_evidence,
        record,
    }
}

/// Minimal W2 `state_records.kind` vocabulary, derived from the operation.
///
/// `Expire` never creates a state record (it tombstones evidence), so its
/// value is unreachable; it is named rather than panicking to keep the mapping
/// total.
pub(crate) const fn state_kind(operation: MutationOperation) -> &'static str {
    match operation {
        MutationOperation::Capture => "episode",
        MutationOperation::Fact | MutationOperation::Correction => "fact",
        MutationOperation::Expire => "retention",
        MutationOperation::Derive => "belief",
    }
}

/// Insert the state record activated by a proposal, inside the activation
/// transaction. Called only from [`crate::continuity`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_state_record(
    tx: &Transaction<'_>,
    state_record_id: MemoryId,
    individual_id: IndividualId,
    domain: MutationDomain,
    subject_key: Option<&str>,
    kind: &str,
    payload: &serde_json::Value,
    created_commit_id: CommitId,
    supersedes: Option<MemoryId>,
    evidence_refs: &[EvidenceId],
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    let backend = |e: rusqlite::Error| ContinuityError::Backend {
        message: e.to_string(),
    };
    tx.execute(
        &format!(
            "INSERT INTO state_records({STATE_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7, ?8, NULL, ?9)"
        ),
        params![
            state_record_id.to_string(),
            individual_id.to_string(),
            domain.as_str(),
            subject_key,
            kind,
            payload.to_string(),
            created_commit_id.to_string(),
            supersedes.map(|s| s.to_string()),
            now.unix_millis(),
        ],
    )
    .map_err(backend)?;
    for evidence_id in evidence_refs {
        tx.execute(
            "INSERT INTO state_record_evidence(state_record_id, evidence_id) VALUES (?1, ?2)
             ON CONFLICT(state_record_id, evidence_id) DO NOTHING",
            params![state_record_id.to_string(), evidence_id.to_string()],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Mark `target` superseded by `replacement`. History is kept: the old row
/// stays, only its lifecycle and back-reference change.
pub(crate) fn mark_superseded(
    tx: &Transaction<'_>,
    target: MemoryId,
    replacement: MemoryId,
) -> Result<(), ContinuityError> {
    let changed = tx
        .execute(
            "UPDATE state_records
             SET lifecycle_state = 'superseded', superseded_by_state_record_id = ?2
             WHERE state_record_id = ?1 AND lifecycle_state = 'active'",
            params![target.to_string(), replacement.to_string()],
        )
        .map_err(|e| ContinuityError::Backend {
            message: e.to_string(),
        })?;
    if changed != 1 {
        return Err(ContinuityError::Corrupt {
            detail: format!(
                "supersession target {target} was not active inside the activation transaction"
            ),
        });
    }
    Ok(())
}

/// Move every active record that rests on `corrected` to `invalidated`.
///
/// "Rests on" is the *root closure* of the record's cited evidence, not just
/// its direct citations. A state record built from a reflection on a summary
/// of a corrected utterance is reached exactly like one that cited the
/// utterance directly: correcting a source must not leave a two-step
/// derivation standing as an independent fact (audit A03).
///
/// This is the re-evaluation edge, not a refutation: the record is taken out
/// of the current view, its row and its provenance are kept, and nothing
/// declares it false. Returns the affected records.
pub(crate) fn invalidate_records_rooted_in(
    tx: &Transaction<'_>,
    individual_id: IndividualId,
    corrected: &[EvidenceId],
    except: Option<MemoryId>,
) -> Result<Vec<MemoryId>, ContinuityError> {
    if corrected.is_empty() {
        return Ok(Vec::new());
    }
    let backend = |e: rusqlite::Error| ContinuityError::Backend {
        message: e.to_string(),
    };

    // Walk backward from `corrected` along support-collapsing edges
    // (`derived_from`, `duplicates`) using indexed joins instead of scanning
    // all `evidence_links` and all active `state_records`.
    // Only root nodes in `corrected` propagate via `resolve_roots`, while every
    // node in `corrected` matches direct citations.
    let mut candidate_rows: Vec<(i64, String)> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    let ind_str = individual_id.to_string();

    for chunk in corrected.chunks(USAGE_BATCH) {
        let seed_values = (1..=chunk.len())
            .map(|i| format!("(?{i})"))
            .collect::<Vec<_>>()
            .join(",");
        let ind_param = chunk.len() + 1;
        let sql = format!(
            "WITH RECURSIVE
             seeds(id) AS (VALUES {seed_values}),
             root_seeds(id) AS (
                 SELECT s.id FROM seeds s
                 WHERE NOT EXISTS (
                     SELECT 1 FROM evidence_links l
                     WHERE l.from_evidence_id = s.id
                       AND l.relation IN ('derived_from', 'duplicates')
                 )
             ),
             derived(id) AS (
                 SELECT id FROM root_seeds
                 UNION
                 SELECT l.from_evidence_id
                 FROM evidence_links l
                 JOIN derived d ON l.to_evidence_id = d.id
                 WHERE l.relation IN ('derived_from', 'duplicates')
             ),
             touched(id) AS (
                 SELECT id FROM seeds
                 UNION
                 SELECT id FROM derived
             )
             SELECT DISTINCT sr.created_at, sr.state_record_id
             FROM state_records sr
             JOIN state_record_evidence sre ON sre.state_record_id = sr.state_record_id
             JOIN touched t ON t.id = sre.evidence_id
             WHERE sr.individual_id = ?{ind_param} AND sr.lifecycle_state = 'active'
             ORDER BY sr.created_at, sr.state_record_id"
        );
        let mut stmt = tx.prepare(&sql).map_err(backend)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let mut params: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        params.push(&ind_str);
        let rows = stmt
            .query_map(params.as_slice(), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(backend)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        for (created_at, raw_id) in rows {
            if seen_ids.insert(raw_id.clone()) {
                candidate_rows.push((created_at, raw_id));
            }
        }
    }
    candidate_rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut affected = Vec::new();
    for (_, raw_id) in candidate_rows {
        let record_id: MemoryId = raw_id.parse().map_err(|e| ContinuityError::Corrupt {
            detail: format!("state_records.state_record_id holds {raw_id:?}: {e}"),
        })?;
        if except == Some(record_id) {
            continue;
        }
        tx.execute(
            "UPDATE state_records SET lifecycle_state = 'invalidated'
             WHERE state_record_id = ?1 AND lifecycle_state = 'active'",
            params![raw_id],
        )
        .map_err(backend)?;
        affected.push(record_id);
    }
    Ok(affected)
}

/// Persist the derivation edges of an activated belief inside the activation
/// transaction. One row per upstream record. Called only from
/// [`crate::continuity`].
pub(crate) fn insert_derivations(
    tx: &Transaction<'_>,
    derived_state_record_id: MemoryId,
    provenance: &DerivationProvenance,
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    let backend = |e: rusqlite::Error| ContinuityError::Backend {
        message: e.to_string(),
    };
    for upstream in &provenance.upstream_state_record_ids {
        tx.execute(
            "INSERT INTO state_derivations(
                 derived_state_record_id, upstream_state_record_id, rule, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(derived_state_record_id, upstream_state_record_id) DO NOTHING",
            params![
                derived_state_record_id.to_string(),
                upstream.to_string(),
                provenance.rule.as_str(),
                now.unix_millis(),
            ],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Invalidate every active belief that (transitively) derives from any of
/// `upstream_ids`, returning the newly-invalidated ids.
///
/// This is the belief side of propagation (W12): when an upstream state record
/// is superseded or invalidated, what was derived from it must leave the
/// current view too — a derived belief can never stay silently divergent from
/// the record it was derived from. The affected records are marked
/// `invalidated` (not asserted false, kept for inspection), matching
/// [`invalidate_records_rooted_in`].
pub(crate) fn invalidate_belief_closure(
    tx: &Transaction<'_>,
    individual_id: IndividualId,
    upstream_ids: &[MemoryId],
) -> Result<Vec<MemoryId>, ContinuityError> {
    if upstream_ids.is_empty() {
        return Ok(Vec::new());
    }
    let backend = |e: rusqlite::Error| ContinuityError::Backend {
        message: e.to_string(),
    };

    let mut affected = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let ind_str = individual_id.to_string();

    for chunk in upstream_ids.chunks(USAGE_BATCH) {
        let seed_values = (1..=chunk.len())
            .map(|i| format!("(?{i})"))
            .collect::<Vec<_>>()
            .join(",");
        let ind_param = chunk.len() + 1;
        let sql = format!(
            "WITH RECURSIVE
             seeds(id) AS (VALUES {seed_values}),
             affected(id) AS (
                 SELECT sd.derived_state_record_id
                 FROM state_derivations sd
                 JOIN seeds s ON sd.upstream_state_record_id = s.id
                 UNION
                 SELECT sd.derived_state_record_id
                 FROM state_derivations sd
                 JOIN affected a ON sd.upstream_state_record_id = a.id
             )
             SELECT sr.created_at, sr.state_record_id
             FROM state_records sr
             JOIN affected a ON a.id = sr.state_record_id
             WHERE sr.individual_id = ?{ind_param} AND sr.lifecycle_state = 'active'
             ORDER BY sr.created_at, sr.state_record_id"
        );
        let mut stmt = tx.prepare(&sql).map_err(backend)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let mut params: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        params.push(&ind_str);
        let rows = stmt
            .query_map(params.as_slice(), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(backend)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        for (_, raw_id) in rows {
            if !seen.insert(raw_id.clone()) {
                continue;
            }
            tx.execute(
                "UPDATE state_records SET lifecycle_state = 'invalidated'
                 WHERE state_record_id = ?1 AND lifecycle_state = 'active'",
                params![raw_id],
            )
            .map_err(backend)?;
            let record_id: MemoryId = raw_id.parse().map_err(|e| ContinuityError::Corrupt {
                detail: format!("state_records.state_record_id holds {raw_id:?}: {e}"),
            })?;
            affected.push(record_id);
        }
    }
    Ok(affected)
}

impl SqliteStore {
    /// The derivation edges of one state record (empty for a claim). For
    /// inspection and tests; read-only and independent of the commit path.
    pub fn derivations_of(
        &self,
        state_record_id: MemoryId,
    ) -> Result<Vec<DerivationEdge>, MemoryError> {
        let conn = self.conn().map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;
        let mut stmt = conn
            .prepare(
                "SELECT derived_state_record_id, upstream_state_record_id, rule
                 FROM state_derivations WHERE derived_state_record_id = ?1
                 ORDER BY upstream_state_record_id",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![state_record_id.to_string()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        rows.into_iter()
            .map(|(derived, upstream, rule)| {
                Ok(DerivationEdge {
                    derived_state_record_id: parse(
                        "state_derivations.derived_state_record_id",
                        &derived,
                    )?,
                    upstream_state_record_id: parse(
                        "state_derivations.upstream_state_record_id",
                        &upstream,
                    )?,
                    rule: parse::<DerivationRule>("state_derivations.rule", &rule)?,
                })
            })
            .collect()
    }

    /// Transitive downstream belief closure of `state_record_ids` over
    /// `state_derivations` — the records that (transitively) derive from them.
    /// Read-only; used by tests and by future retention propagation.
    pub fn downstream_beliefs(
        &self,
        state_record_ids: &[MemoryId],
    ) -> Result<Vec<MemoryId>, MemoryError> {
        let conn = self.conn().map_err(|e| MemoryError::Backend {
            message: e.to_string(),
        })?;
        invalidate_belief_closure_ids(&conn, state_record_ids)
    }
}

/// Read-only variant of [`invalidate_belief_closure`]: resolves the transitive
/// downstream belief ids without mutating any lifecycle state.
fn invalidate_belief_closure_ids(
    conn: &Connection,
    upstream_ids: &[MemoryId],
) -> Result<Vec<MemoryId>, MemoryError> {
    if upstream_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut affected: Vec<MemoryId> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for chunk in upstream_ids.chunks(USAGE_BATCH) {
        let seed_values = (1..=chunk.len())
            .map(|i| format!("(?{i})"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH RECURSIVE
             seeds(id) AS (VALUES {seed_values}),
             affected(id) AS (
                 SELECT sd.derived_state_record_id
                 FROM state_derivations sd
                 JOIN seeds s ON sd.upstream_state_record_id = s.id
                 UNION
                 SELECT sd.derived_state_record_id
                 FROM state_derivations sd
                 JOIN affected a ON sd.upstream_state_record_id = a.id
             )
             SELECT DISTINCT sr.state_record_id
             FROM state_records sr
             JOIN affected a ON a.id = sr.state_record_id
             ORDER BY sr.state_record_id"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sqlite)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let params: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(params.as_slice(), |r| r.get::<_, String>(0))
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        for raw_id in rows {
            if seen.insert(raw_id.clone()) {
                affected.push(parse("state_records.state_record_id", &raw_id)?);
            }
        }
    }
    Ok(affected)
}

//! Retention planning and enforcement on SQLite (phase-3 W10, audit A04).
//!
//! Planning is read-only and deterministic: it answers "which live records are
//! due for this class at this instant, and what else would have to go with
//! them". Enforcement happens only inside [`crate::continuity`]'s activation
//! transaction, using a verified [`RetentionDecision`] carried by an
//! `episodic.expire` proposal. There is deliberately no public "delete
//! evidence" method: a deletion that is not an activated canonical commit does
//! not exist.
//!
//! Derived material is handled by rebuilding, not by trusting it:
//! `utterance_index*` rows for the closure are purged (so nothing keeps the
//! text reachable), state records that cite the closure are invalidated and
//! their payloads tombstoned, and pending C0 proposals that rest on a deleted
//! reflection are quarantined. The surviving canonical evidence is still the
//! source those views can be rebuilt from.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use kamimusuhi_core::continuity::ContinuityError;
use kamimusuhi_core::evidence::{EvidenceError, RetentionClass};
use kamimusuhi_core::ids::{C0ProposalId, CommitId, EvidenceId, IndividualId, MemoryId, ReceiptId};
use kamimusuhi_core::mutation::{MutationProposal, ReasonCode};
use kamimusuhi_core::retention::{
    EvidenceDeletion, RetentionDecision, RetentionPlan, RetentionPolicyV0, RetentionReason,
};
use kamimusuhi_core::time::UtcTimestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};

use crate::store::SqliteStore;

const RISK_BATCH: usize = 400;

fn placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn backend(detail: impl std::fmt::Display) -> EvidenceError {
    EvidenceError::Backend {
        message: detail.to_string(),
    }
}

fn continuity_backend(detail: impl std::fmt::Display) -> ContinuityError {
    ContinuityError::Backend {
        message: detail.to_string(),
    }
}

fn corrupt(detail: impl Into<String>) -> EvidenceError {
    EvidenceError::Corrupt {
        detail: detail.into(),
    }
}

fn parse<T>(field: &str, text: &str) -> Result<T, EvidenceError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    text.parse::<T>()
        .map_err(|e| corrupt(format!("column {field} holds {text:?}: {e}")))
}

fn individual_exists(
    conn: &Connection,
    individual_id: IndividualId,
) -> Result<bool, EvidenceError> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM individuals WHERE individual_id = ?1",
        params![individual_id.to_string()],
        |r| r.get(0),
    )
    .map_err(backend)
}

/// Live records of `class` that are due at `now`, oldest first.
fn due_targets_in(
    conn: &Connection,
    individual_id: IndividualId,
    class: RetentionClass,
    cutoff: UtcTimestamp,
) -> Result<Vec<EvidenceId>, EvidenceError> {
    let mut stmt = conn
        .prepare(
            "SELECT evidence_id FROM evidence_records
             WHERE individual_id = ?1
               AND retention_class = ?2
               AND deleted_at IS NULL
               AND created_at <= ?3
             ORDER BY created_at, evidence_id",
        )
        .map_err(backend)?;
    stmt.query_map(
        params![
            individual_id.to_string(),
            class.as_str(),
            cutoff.unix_millis()
        ],
        |row| row.get::<_, String>(0),
    )
    .map_err(backend)?
    .map(|row| {
        let raw = row.map_err(backend)?;
        parse("evidence_records.evidence_id", &raw)
    })
    .collect()
}

/// Forward closure plus, per member, the due target(s) it descends from.
type Closure = (Vec<EvidenceId>, BTreeMap<EvidenceId, Vec<EvidenceId>>);

/// Forward closure over `derived_from`/`duplicates`, including the seeds.
///
/// The second value maps each closure member to the due target(s) it descends
/// from, so the ledger can say which lineage pulled it in. Deleted records are
/// excluded: they are already out of the live graph.
fn closure_in(
    conn: &Connection,
    individual_id: IndividualId,
    targets: &[EvidenceId],
) -> Result<Closure, EvidenceError> {
    let mut origins: BTreeMap<EvidenceId, BTreeSet<EvidenceId>> = BTreeMap::new();
    for chunk in targets.chunks(RISK_BATCH) {
        let seed_values = (1..=chunk.len())
            .map(|i| format!("(?{i})"))
            .collect::<Vec<_>>()
            .join(",");
        let individual_param = chunk.len() + 1;
        let sql = format!(
            "WITH RECURSIVE
             seeds(id) AS (VALUES {seed_values}),
             reach(id, origin) AS (
                 SELECT id, id FROM seeds
                 UNION
                 SELECT l.from_evidence_id, r.origin
                 FROM evidence_links l
                 JOIN reach r ON l.to_evidence_id = r.id
                 JOIN evidence_records e ON e.evidence_id = l.from_evidence_id
                 WHERE l.relation IN ('derived_from', 'duplicates')
                   AND e.individual_id = ?{individual_param}
                   AND e.deleted_at IS NULL
             )
             SELECT id, origin FROM reach ORDER BY id, origin"
        );
        let mut stmt = conn.prepare(&sql).map_err(backend)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let mut bind: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let individual = individual_id.to_string();
        bind.push(&individual);
        let rows = stmt
            .query_map(bind.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(backend)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        for (raw_id, raw_origin) in rows {
            let id = parse("evidence_records.evidence_id", &raw_id)?;
            let origin = parse("evidence_records.evidence_id", &raw_origin)?;
            origins.entry(id).or_default().insert(origin);
        }
    }
    let mut closure: Vec<EvidenceId> = origins.keys().copied().collect();
    closure.sort_unstable();
    let origins = origins
        .into_iter()
        .map(|(id, set)| (id, set.into_iter().collect()))
        .collect();
    Ok((closure, origins))
}

#[derive(Debug, Clone)]
pub(crate) struct StateRisk {
    pub(crate) state_record_id: MemoryId,
    pub(crate) lifecycle: String,
    pub(crate) created_commit_id: CommitId,
}

fn state_records_at_risk_in(
    conn: &Connection,
    individual_id: IndividualId,
    closure: &[EvidenceId],
) -> Result<Vec<StateRisk>, EvidenceError> {
    let mut seen = HashSet::new();
    let mut rows: Vec<(i64, String, StateRisk)> = Vec::new();
    for chunk in closure.chunks(RISK_BATCH) {
        let sql = format!(
            "SELECT DISTINCT sr.created_at, sr.state_record_id, sr.lifecycle_state,
                             sr.created_commit_id
             FROM state_records sr
             JOIN state_record_evidence sre ON sre.state_record_id = sr.state_record_id
             WHERE sr.individual_id = ?{ind} AND sre.evidence_id IN ({ids})
             ORDER BY sr.created_at, sr.state_record_id",
            ind = chunk.len() + 1,
            ids = placeholders(chunk.len()),
        );
        let mut stmt = conn.prepare(&sql).map_err(backend)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let mut bind: Vec<&dyn rusqlite::ToSql> =
            raw_ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let individual = individual_id.to_string();
        bind.push(&individual);
        let found = stmt
            .query_map(bind.as_slice(), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(backend)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        for (created_at, raw_id, lifecycle, raw_commit) in found {
            if !seen.insert(raw_id.clone()) {
                continue;
            }
            rows.push((
                created_at,
                raw_id.clone(),
                StateRisk {
                    state_record_id: parse("state_records.state_record_id", &raw_id)?,
                    lifecycle,
                    created_commit_id: parse("state_records.created_commit_id", &raw_commit)?,
                },
            ));
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(rows.into_iter().map(|(_, _, risk)| risk).collect())
}

fn receipts_for_commits_in(
    conn: &Connection,
    commits: &[CommitId],
) -> Result<Vec<ReceiptId>, EvidenceError> {
    let mut out = BTreeSet::new();
    for chunk in commits.chunks(RISK_BATCH) {
        let sql = format!(
            "SELECT receipt_id FROM activation_receipts WHERE commit_id IN ({})",
            placeholders(chunk.len())
        );
        let mut stmt = conn.prepare(&sql).map_err(backend)?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let rows = stmt
            .query_map(params_from_iter(raw_ids.iter()), |row| {
                row.get::<_, String>(0)
            })
            .map_err(backend)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        for raw in rows {
            out.insert(parse("activation_receipts.receipt_id", &raw)?);
        }
    }
    Ok(out.into_iter().collect())
}

fn pending_c0_at_risk_in(
    conn: &Connection,
    individual_id: IndividualId,
    closure: &BTreeSet<EvidenceId>,
) -> Result<Vec<C0ProposalId>, EvidenceError> {
    if closure.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT proposal_id, reflection_id, evidence_refs_json
             FROM c0_proposals
             WHERE individual_id = ?1 AND status = 'pending'
             ORDER BY created_at, proposal_id",
        )
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![individual_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(backend)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(backend)?;
    let mut out = Vec::new();
    for (raw_id, reflection, raw_refs) in rows {
        let reflected = reflection
            .as_deref()
            .and_then(|raw| raw.parse::<EvidenceId>().ok())
            .is_some_and(|id| closure.contains(&id));
        let cited = serde_json::from_str::<Vec<EvidenceId>>(&raw_refs)
            .unwrap_or_default()
            .into_iter()
            .any(|id| closure.contains(&id));
        if reflected || cited {
            out.push(parse("c0_proposals.proposal_id", &raw_id)?);
        }
    }
    Ok(out)
}

fn plan_at(
    conn: &Connection,
    individual_id: IndividualId,
    class: RetentionClass,
    policy: RetentionPolicyV0,
    now: UtcTimestamp,
) -> Result<RetentionPlan, EvidenceError> {
    if !individual_exists(conn, individual_id)? {
        return Err(EvidenceError::IndividualNotFound(individual_id));
    }
    let cutoff = policy.cutoff(class, now).unwrap_or(now);
    let targets = due_targets_in(conn, individual_id, class, cutoff)?;
    let (closure, _origins) = closure_in(conn, individual_id, &targets)?;
    let states = state_records_at_risk_in(conn, individual_id, &closure)?;
    let commits: Vec<CommitId> = states.iter().map(|s| s.created_commit_id).collect();
    let receipts = receipts_for_commits_in(conn, &commits)?;
    let closure_set: BTreeSet<EvidenceId> = closure.iter().copied().collect();
    let c0 = pending_c0_at_risk_in(conn, individual_id, &closure_set)?;
    Ok(RetentionPlan {
        decision: RetentionDecision {
            retention_class: class,
            reason: RetentionReason::TtlExpired,
            cutoff,
            targets,
            closure,
        },
        state_records_at_risk: states.iter().map(|s| s.state_record_id).collect(),
        c0_proposals_at_risk: c0,
        lineage_receipts_at_risk: receipts,
    })
}

/// A decision that has been checked against the transaction's live state.
pub(crate) struct VerifiedRetention {
    pub decision: RetentionDecision,
    pub origins: BTreeMap<EvidenceId, Vec<EvidenceId>>,
    pub records: Vec<(EvidenceId, RetentionClass)>,
    pub states: Vec<StateRisk>,
    pub c0: Vec<C0ProposalId>,
}

/// Rejection raised before a retention proposal is recorded.
pub(crate) type RetentionRejection = (ReasonCode, String);

/// Authoritatively re-check a retention proposal inside the write transaction.
///
/// The policy checked the proposal before the head was locked; between then and
/// now the lineage could have grown or the clock could have moved backwards.
/// Both are reasons to refuse rather than delete a different set than the one
/// the decision names.
pub(crate) fn verify_retention_in(
    tx: &Transaction<'_>,
    individual_id: IndividualId,
    proposal: &MutationProposal,
    now: UtcTimestamp,
) -> Result<VerifiedRetention, RetentionRejection> {
    let backend_rejection = |e: EvidenceError| {
        (
            ReasonCode::MalformedProposal,
            format!("retention check: {e}"),
        )
    };
    let decision: RetentionDecision =
        serde_json::from_value(proposal.candidate.clone()).map_err(|e| {
            (
                ReasonCode::MalformedProposal,
                format!("retention candidate is not a retention decision: {e}"),
            )
        })?;
    if !decision.is_well_formed() {
        return Err((
            ReasonCode::MalformedProposal,
            "retention decision has nil, duplicate, or non-subset ids".to_owned(),
        ));
    }
    let cited: BTreeSet<EvidenceId> = proposal.evidence_refs.iter().copied().collect();
    if cited != decision.closure_set() || proposal.evidence_refs.len() != decision.closure.len() {
        return Err((
            ReasonCode::RetentionClosureMismatch,
            "proposal evidence_refs must be exactly the retention closure".to_owned(),
        ));
    }
    let Some(policy_cutoff) = RetentionPolicyV0::DEFAULT.cutoff(decision.retention_class, now)
    else {
        return Err((
            ReasonCode::RetentionNotDue,
            format!("retention class {} is disabled", decision.retention_class),
        ));
    };
    if decision.cutoff.unix_millis() > policy_cutoff.unix_millis() {
        return Err((
            ReasonCode::RetentionNotDue,
            "retention cutoff is later than the policy permits".to_owned(),
        ));
    }

    // Every cited record must be live, owned here, and present. A record that
    // vanished or was deleted since the policy ran makes the closure stale.
    let mut records = Vec::with_capacity(decision.closure.len());
    for chunk in decision.closure.chunks(RISK_BATCH) {
        let sql = format!(
            "SELECT evidence_id, individual_id, retention_class, created_at, deleted_at
             FROM evidence_records WHERE evidence_id IN ({})",
            placeholders(chunk.len())
        );
        let mut stmt = tx.prepare(&sql).map_err(|e| {
            backend_rejection(EvidenceError::Backend {
                message: e.to_string(),
            })
        })?;
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let rows = stmt
            .query_map(params_from_iter(raw_ids.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })
            .map_err(|e| {
                backend_rejection(EvidenceError::Backend {
                    message: e.to_string(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                backend_rejection(EvidenceError::Backend {
                    message: e.to_string(),
                })
            })?;
        for (raw_id, raw_individual, raw_class, created_at, deleted_at) in rows {
            if raw_individual != individual_id.to_string() {
                return Err((
                    ReasonCode::EvidenceOwnerMismatch,
                    format!("retention target {raw_id} belongs to another individual"),
                ));
            }
            if deleted_at.is_some() {
                return Err((
                    ReasonCode::RetentionTargetInvalid,
                    format!("retention target {raw_id} was already deleted"),
                ));
            }
            let id = raw_id.parse::<EvidenceId>().map_err(|_| {
                (
                    ReasonCode::MalformedProposal,
                    format!("stored evidence id {raw_id:?} is malformed"),
                )
            })?;
            let class = raw_class.parse::<RetentionClass>().map_err(|_| {
                (
                    ReasonCode::MalformedProposal,
                    format!("stored retention class {raw_class:?} is unknown"),
                )
            })?;
            if created_at < 0 {
                return Err((
                    ReasonCode::MalformedProposal,
                    format!("stored created_at for {raw_id} is negative"),
                ));
            }
            records.push((id, class));
        }
    }
    if records.len() != decision.closure.len() {
        return Err((
            ReasonCode::RetentionClosureMismatch,
            "a record in the closure no longer exists".to_owned(),
        ));
    }
    let record_classes: BTreeMap<EvidenceId, RetentionClass> = records.into_iter().collect();

    // Targets must be due by their own class and age, not merely cited.
    for target in &decision.targets {
        let Some(class) = record_classes.get(target).copied() else {
            return Err((
                ReasonCode::RetentionClosureMismatch,
                format!("retention target {target} is not in the closure"),
            ));
        };
        if class != decision.retention_class {
            return Err((
                ReasonCode::RetentionClassMismatch,
                format!(
                    "retention target {target} is {class} but the decision is {}",
                    decision.retention_class
                ),
            ));
        }
        let created_at: Option<i64> = tx
            .query_row(
                "SELECT created_at FROM evidence_records WHERE evidence_id = ?1",
                params![target.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                backend_rejection(EvidenceError::Backend {
                    message: e.to_string(),
                })
            })?;
        let Some(created_at) = created_at else {
            return Err((
                ReasonCode::RetentionClosureMismatch,
                format!("retention target {target} disappeared"),
            ));
        };
        if created_at > decision.cutoff.unix_millis() {
            return Err((
                ReasonCode::RetentionNotDue,
                format!("retention target {target} is newer than the cutoff"),
            ));
        }
    }

    // The closure must be exactly what today's lineage says it is. A new
    // descendant means a retry with a re-planned decision, not a silent
    // partial deletion.
    let (live_closure, origins) =
        closure_in(tx, individual_id, &decision.targets).map_err(backend_rejection)?;
    if live_closure.len() != decision.closure.len()
        || live_closure.iter().copied().collect::<BTreeSet<_>>() != decision.closure_set()
    {
        return Err((
            ReasonCode::RetentionClosureMismatch,
            format!(
                "decision closure does not match the live closure ({} vs {})",
                decision.closure.len(),
                live_closure.len()
            ),
        ));
    }

    let states =
        state_records_at_risk_in(tx, individual_id, &live_closure).map_err(backend_rejection)?;
    let closure_set: BTreeSet<EvidenceId> = live_closure.iter().copied().collect();
    let c0 = pending_c0_at_risk_in(tx, individual_id, &closure_set).map_err(backend_rejection)?;
    let records = live_closure
        .iter()
        .filter_map(|id| record_classes.get(id).map(|class| (*id, *class)))
        .collect();

    Ok(VerifiedRetention {
        decision,
        origins,
        records,
        states,
        c0,
    })
}

/// What one applied retention decision touched. Used to build the audit event.
pub(crate) struct AppliedRetention {
    pub deleted: Vec<EvidenceId>,
    pub invalidated_state_records: Vec<MemoryId>,
    pub scrubbed_state_records: Vec<MemoryId>,
    pub lineage_receipts: Vec<ReceiptId>,
    pub purged_index_rows: usize,
    pub quarantined_c0_proposals: Vec<C0ProposalId>,
}

fn index_map_count(tx: &Transaction<'_>, ids: &[EvidenceId]) -> Result<usize, ContinuityError> {
    let mut count = 0;
    for chunk in ids.chunks(RISK_BATCH) {
        let sql = format!(
            "SELECT COUNT(*) FROM utterance_index_map WHERE evidence_id IN ({})",
            placeholders(chunk.len())
        );
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        count += tx
            .query_row(&sql, params_from_iter(raw_ids.iter()), |row| {
                row.get::<_, i64>(0)
            })
            .map_err(continuity_backend)?
            .max(0) as usize;
    }
    Ok(count)
}

fn purge_index_in(tx: &Transaction<'_>, ids: &[EvidenceId]) -> Result<usize, ContinuityError> {
    let purged = index_map_count(tx, ids)?;
    for chunk in ids.chunks(RISK_BATCH) {
        let ids_sql = placeholders(chunk.len());
        let raw_ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        let fts_sql = format!(
            "DELETE FROM utterance_index WHERE rowid IN (
                 SELECT fts_rowid FROM utterance_index_map WHERE evidence_id IN ({ids_sql})
             )"
        );
        tx.execute(&fts_sql, params_from_iter(raw_ids.iter()))
            .map_err(continuity_backend)?;
        let map_sql = format!("DELETE FROM utterance_index_map WHERE evidence_id IN ({ids_sql})");
        tx.execute(&map_sql, params_from_iter(raw_ids.iter()))
            .map_err(continuity_backend)?;
    }
    Ok(purged)
}

/// Apply a verified decision inside the activation transaction.
///
/// `commit_id` and `receipt_id` are minted by the caller for the commit that
/// authorises this deletion; the ledger rows reference them (the foreign keys
/// are deferred because the commit/receipt rows are written later in the same
/// transaction).
pub(crate) fn apply_retention_in(
    tx: &Transaction<'_>,
    individual_id: IndividualId,
    proposal: &MutationProposal,
    verified: &VerifiedRetention,
    commit_id: CommitId,
    receipt_id: ReceiptId,
    now: UtcTimestamp,
) -> Result<AppliedRetention, ContinuityError> {
    let decision = &verified.decision;
    let target_set = decision.target_set();
    let mut deleted = Vec::with_capacity(verified.records.len());
    let tombstone = serde_json::json!({
        "retention_deleted": true,
        "reason": decision.reason.as_str(),
        "retention_class": decision.retention_class.as_str(),
    })
    .to_string();

    for (evidence_id, class) in &verified.records {
        let changed = tx
            .execute(
                "UPDATE evidence_records
                 SET payload_json = ?1, content_digest = NULL,
                     retention_class = 'ephemeral', deleted_at = ?2
                 WHERE evidence_id = ?3 AND individual_id = ?4 AND deleted_at IS NULL",
                params![
                    tombstone,
                    now.unix_millis(),
                    evidence_id.to_string(),
                    individual_id.to_string(),
                ],
            )
            .map_err(continuity_backend)?;
        if changed != 1 {
            return Err(ContinuityError::Corrupt {
                detail: format!("evidence {evidence_id} changed inside the deletion transaction"),
            });
        }
        let is_target = target_set.contains(evidence_id);
        let origins = if is_target {
            Vec::new()
        } else {
            verified
                .origins
                .get(evidence_id)
                .cloned()
                .unwrap_or_default()
        };
        tx.execute(
            "INSERT INTO evidence_deletions(
                 evidence_id, individual_id, retention_class, reason, is_target,
                 origin_targets_json, proposal_id, commit_id, receipt_id, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                evidence_id.to_string(),
                individual_id.to_string(),
                class.as_str(),
                decision.reason.as_str(),
                i64::from(is_target),
                serde_json::to_string(&origins)
                    .map_err(|e| continuity_backend(format!("serialize retention origins: {e}")))?,
                proposal.proposal_id.to_string(),
                commit_id.to_string(),
                receipt_id.to_string(),
                now.unix_millis(),
            ],
        )
        .map_err(continuity_backend)?;
        deleted.push(*evidence_id);
    }

    let purged_index_rows = purge_index_in(tx, &deleted)?;

    let mut invalidated = Vec::new();
    let mut scrubbed = Vec::new();
    for state in &verified.states {
        let payload = serde_json::json!({
            "retention_deleted": true,
            "reason": decision.reason.as_str(),
            "state_record_id": state.state_record_id,
        })
        .to_string();
        let changed = tx
            .execute(
                "UPDATE state_records
                 SET lifecycle_state = CASE WHEN lifecycle_state = 'active'
                                            THEN 'invalidated'
                                            ELSE lifecycle_state END,
                     payload_json = ?2
                 WHERE state_record_id = ?1 AND individual_id = ?3",
                params![
                    state.state_record_id.to_string(),
                    payload,
                    individual_id.to_string(),
                ],
            )
            .map_err(continuity_backend)?;
        if changed != 1 {
            return Err(ContinuityError::Corrupt {
                detail: format!(
                    "state record {} changed inside the retention transaction",
                    state.state_record_id
                ),
            });
        }
        scrubbed.push(state.state_record_id);
        if state.lifecycle == "active" {
            invalidated.push(state.state_record_id);
        }
    }
    let commits: Vec<CommitId> = verified
        .states
        .iter()
        .map(|s| s.created_commit_id)
        .collect();
    let lineage_receipts =
        receipts_for_commits_in(tx, &commits).map_err(|e| ContinuityError::Backend {
            message: e.to_string(),
        })?;

    let mut quarantined = Vec::new();
    for proposal_id in &verified.c0 {
        let changed = tx
            .execute(
                "UPDATE c0_proposals
                 SET status = 'quarantined', rejection_reason = 'retention_expired',
                     proposed_value_json = 'null', decided_at = ?2
                 WHERE proposal_id = ?1 AND status = 'pending'",
                params![proposal_id.to_string(), now.unix_millis()],
            )
            .map_err(continuity_backend)?;
        if changed == 1 {
            quarantined.push(*proposal_id);
        }
    }

    Ok(AppliedRetention {
        deleted,
        invalidated_state_records: invalidated,
        scrubbed_state_records: scrubbed,
        lineage_receipts,
        purged_index_rows,
        quarantined_c0_proposals: quarantined,
    })
}

impl SqliteStore {
    /// Plan retention for one class at the store's current wall clock.
    pub fn plan_retention(
        &self,
        individual_id: IndividualId,
        class: RetentionClass,
    ) -> Result<RetentionPlan, EvidenceError> {
        self.plan_retention_at(individual_id, class, self.clock().now_utc())
    }

    /// Plan retention for one class at an explicit instant. Deterministic:
    /// the same store and instant always produce the same decision.
    pub fn plan_retention_at(
        &self,
        individual_id: IndividualId,
        class: RetentionClass,
        now: UtcTimestamp,
    ) -> Result<RetentionPlan, EvidenceError> {
        let conn = self.conn().map_err(backend)?;
        plan_at(&conn, individual_id, class, RetentionPolicyV0::DEFAULT, now)
    }

    /// The deletion ledger row for one record, if retention removed it.
    pub fn evidence_deletion(
        &self,
        evidence_id: EvidenceId,
    ) -> Result<Option<EvidenceDeletion>, EvidenceError> {
        let conn = self.conn().map_err(backend)?;
        read_deletion(
            &conn,
            "SELECT evidence_id, individual_id, retention_class, reason, is_target,
                    origin_targets_json, proposal_id, commit_id, receipt_id, deleted_at
             FROM evidence_deletions WHERE evidence_id = ?1",
            params![evidence_id.to_string()],
        )
    }

    /// Every deletion this individual has recorded, oldest first.
    pub fn evidence_deletions(
        &self,
        individual_id: IndividualId,
    ) -> Result<Vec<EvidenceDeletion>, EvidenceError> {
        let conn = self.conn().map_err(backend)?;
        let mut stmt = conn
            .prepare(
                "SELECT evidence_id, individual_id, retention_class, reason, is_target,
                        origin_targets_json, proposal_id, commit_id, receipt_id, deleted_at
                 FROM evidence_deletions
                 WHERE individual_id = ?1
                 ORDER BY deleted_at, deletion_seq",
            )
            .map_err(backend)?;
        stmt.query_map(params![individual_id.to_string()], deletion_from_row)
            .map_err(backend)?
            .map(|row| row.map_err(backend).and_then(build_deletion))
            .collect()
    }
}

type DeletionRow = (
    String,
    String,
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    i64,
);

fn deletion_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeletionRow> {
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
    ))
}

fn build_deletion(row: DeletionRow) -> Result<EvidenceDeletion, EvidenceError> {
    let (
        evidence_id,
        individual_id,
        retention_class,
        reason,
        is_target,
        origins,
        proposal_id,
        commit_id,
        receipt_id,
        deleted_at,
    ) = row;
    let reason = match reason.as_str() {
        "ttl_expired" => RetentionReason::TtlExpired,
        other => {
            return Err(corrupt(format!(
                "evidence_deletions.reason holds unknown value {other:?}"
            )));
        }
    };
    Ok(EvidenceDeletion {
        evidence_id: parse("evidence_deletions.evidence_id", &evidence_id)?,
        individual_id: parse("evidence_deletions.individual_id", &individual_id)?,
        retention_class: parse("evidence_deletions.retention_class", &retention_class)?,
        reason,
        is_target: is_target != 0,
        origin_targets: serde_json::from_str::<Vec<EvidenceId>>(&origins)
            .map_err(|e| corrupt(format!("evidence_deletions origins are not JSON: {e}")))?,
        proposal_id: parse("evidence_deletions.proposal_id", &proposal_id)?,
        commit_id: parse("evidence_deletions.commit_id", &commit_id)?,
        receipt_id: parse("evidence_deletions.receipt_id", &receipt_id)?,
        deleted_at: UtcTimestamp::from_unix_millis(deleted_at),
    })
}

fn read_deletion(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<EvidenceDeletion>, EvidenceError> {
    conn.query_row(sql, params, deletion_from_row)
        .optional()
        .map_err(backend)?
        .map(build_deletion)
        .transpose()
}

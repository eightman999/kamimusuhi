//! `ContinuityStore` on SQLite: root creation, head recovery, writer fencing
//! and the atomic activation transaction (phase-1 plan §7).

use std::str::FromStr;

use kamimusuhi_core::audit::{AuditEvent, AuditKind};
use kamimusuhi_core::belief::{DerivationProvenance, DerivationRule};
use kamimusuhi_core::continuity::{
    ActivationOutcome, ActivationReceipt, CanonicalCommit, ContinuityError, ContinuityHead,
    ContinuityStore, ExpectedHead, Generation, Individual, IndividualBootstrap, NewIndividual,
    WriterEpoch, WriterIdentity,
};
use kamimusuhi_core::domain_separation::{
    SeparationContext, check_belief_derivation, check_domain_separation,
};
use kamimusuhi_core::ids::{
    AuditEventId, BootId, CommitId, EvidenceId, IndividualId, MemoryId, NodeId, PolicyVersion,
    ProposalId, ReceiptId,
};
use kamimusuhi_core::lineage::{
    LineageAdoption, LineageError, LineageExport, LineageRelation, compare_lineage,
    validate_remote_lineage,
};
use kamimusuhi_core::mutation::{
    Disposition, MutationDecision, MutationDomain, MutationOperation, MutationProposal, ReasonCode,
};
use kamimusuhi_core::time::UtcTimestamp;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter,
};

use crate::error::map_sqlite;
use crate::evidence::{corrected_by, facts_in};
use crate::failpoints::Failpoint;
use crate::memory::{
    insert_derivations, insert_state_record, invalidate_belief_closure,
    invalidate_records_rooted_in, mark_superseded, state_facts_in, state_kind,
};
use crate::store::SqliteStore;

fn corrupt(detail: impl Into<String>) -> ContinuityError {
    ContinuityError::Corrupt {
        detail: detail.into(),
    }
}

fn parse<T: FromStr>(field: &str, text: &str) -> Result<T, ContinuityError>
where
    T::Err: std::fmt::Display,
{
    text.parse::<T>()
        .map_err(|e| corrupt(format!("column {field} holds {text:?}: {e}")))
}

fn parse_opt<T: FromStr>(field: &str, text: Option<String>) -> Result<Option<T>, ContinuityError>
where
    T::Err: std::fmt::Display,
{
    text.map(|t| parse(field, &t)).transpose()
}

fn ts(millis: i64) -> UtcTimestamp {
    UtcTimestamp::from_unix_millis(millis)
}

fn to_i64(value: u64, field: &str) -> Result<i64, ContinuityError> {
    i64::try_from(value)
        .map_err(|_| corrupt(format!("{field} {value} does not fit SQLite INTEGER")))
}

fn from_i64(value: i64, field: &str) -> Result<u64, ContinuityError> {
    u64::try_from(value)
        .map_err(|_| corrupt(format!("column {field} holds negative value {value}")))
}

/// Snapshot of head + writer epoch as read inside a transaction.
struct HeadRow {
    commit_id: CommitId,
    generation: Generation,
    writer_epoch: WriterEpoch,
    updated_at: UtcTimestamp,
}

fn read_head_row(
    conn: &Connection,
    individual_id: IndividualId,
) -> Result<Option<HeadRow>, ContinuityError> {
    let id = individual_id.to_string();
    let epoch: Option<i64> = conn
        .query_row(
            "SELECT current_writer_epoch FROM individuals WHERE individual_id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sqlite)?;
    let Some(epoch) = epoch else {
        return Ok(None);
    };
    let head: Option<(String, i64, i64)> = conn
        .query_row(
            "SELECT commit_id, generation, updated_at FROM continuity_heads WHERE individual_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(map_sqlite)?;
    let Some((commit_id, generation, updated_at)) = head else {
        return Err(corrupt(format!(
            "individual {individual_id} exists but has no continuity head"
        )));
    };
    Ok(Some(HeadRow {
        commit_id: parse("continuity_heads.commit_id", &commit_id)?,
        generation: Generation(from_i64(generation, "continuity_heads.generation")?),
        writer_epoch: WriterEpoch(from_i64(epoch, "individuals.current_writer_epoch")?),
        updated_at: ts(updated_at),
    }))
}

fn receipt_from_row(
    row: &Row<'_>,
) -> rusqlite::Result<(String, String, String, String, String, i64, i64)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

const RECEIPT_COLUMNS: &str = "receipt_id, individual_id, proposal_id, commit_id, predecessor_commit_id, generation, created_at";

fn build_receipt(
    (receipt_id, individual_id, proposal_id, commit_id, predecessor, generation, created_at): (
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
    ),
) -> Result<ActivationReceipt, ContinuityError> {
    Ok(ActivationReceipt {
        receipt_id: parse("activation_receipts.receipt_id", &receipt_id)?,
        individual_id: parse("activation_receipts.individual_id", &individual_id)?,
        proposal_id: parse("activation_receipts.proposal_id", &proposal_id)?,
        commit_id: parse("activation_receipts.commit_id", &commit_id)?,
        predecessor_commit_id: parse("activation_receipts.predecessor_commit_id", &predecessor)?,
        generation: Generation(from_i64(generation, "activation_receipts.generation")?),
        created_at: ts(created_at),
    })
}

fn find_receipt_in(
    conn: &Connection,
    proposal_id: ProposalId,
) -> Result<Option<ActivationReceipt>, ContinuityError> {
    conn.query_row(
        &format!("SELECT {RECEIPT_COLUMNS} FROM activation_receipts WHERE proposal_id = ?1"),
        params![proposal_id.to_string()],
        receipt_from_row,
    )
    .optional()
    .map_err(map_sqlite)?
    .map(build_receipt)
    .transpose()
}

fn find_receipt_by_key_in(
    conn: &Connection,
    individual_id: IndividualId,
    idempotency_key: &str,
) -> Result<Option<(ActivationReceipt, String)>, ContinuityError> {
    let row = conn
        .query_row(
            "SELECT r.receipt_id, r.individual_id, r.proposal_id, r.commit_id, r.predecessor_commit_id,
                    r.generation, r.created_at, p.payload_fingerprint
             FROM activation_receipts r
             JOIN mutation_proposals p ON p.proposal_id = r.proposal_id
             WHERE r.individual_id = ?1 AND r.idempotency_key = ?2",
            params![individual_id.to_string(), idempotency_key],
            |row| {
                Ok((
                    receipt_from_row(row)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .optional()
        .map_err(map_sqlite)?;
    row.map(|(r, fp)| Ok((build_receipt(r)?, fp))).transpose()
}

fn find_decision_in(
    conn: &Connection,
    proposal_id: ProposalId,
) -> Result<Option<MutationDecision>, ContinuityError> {
    let row: Option<(String, String, Option<String>, i64, i64)> = conn
        .query_row(
            "SELECT disposition, reason_code, detail, policy_version, decided_at
             FROM mutation_decisions WHERE proposal_id = ?1",
            params![proposal_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(map_sqlite)?;
    row.map(
        |(disposition, reason_code, detail, policy_version, decided_at)| {
            Ok(MutationDecision {
                proposal_id,
                disposition: parse("mutation_decisions.disposition", &disposition)?,
                reason_code: parse("mutation_decisions.reason_code", &reason_code)?,
                detail,
                policy_version: PolicyVersion(u32::try_from(policy_version).map_err(|_| {
                    corrupt(format!("policy_version {policy_version} out of range"))
                })?),
                decided_at: ts(decided_at),
            })
        },
    )
    .transpose()
}

fn insert_proposal(
    tx: &Transaction<'_>,
    proposal: &MutationProposal,
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    let evidence_refs =
        serde_json::to_string(&proposal.evidence_refs).map_err(|e| ContinuityError::Backend {
            message: format!("serialize evidence_refs: {e}"),
        })?;
    let requested_by =
        serde_json::to_string(&proposal.requested_by).map_err(|e| ContinuityError::Backend {
            message: format!("serialize requested_by: {e}"),
        })?;
    let derivation_json = derivation_json(proposal)?;
    tx.execute(
        "INSERT INTO mutation_proposals(
            proposal_id, individual_id, domain, operation, subject_key, candidate_json,
            expected_commit_id, expected_generation, evidence_refs_json, origin_class,
            requested_by_json, writer_epoch, policy_version, idempotency_key,
            payload_fingerprint, created_at, recorded_at, supersedes_state_record_id,
            derivation_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            proposal.proposal_id.to_string(),
            proposal.individual_id.to_string(),
            proposal.domain.as_str(),
            proposal.operation.as_str(),
            proposal.subject_key,
            proposal.candidate.to_string(),
            proposal.expected_head.commit_id.to_string(),
            to_i64(proposal.expected_head.generation.0, "expected_generation")?,
            evidence_refs,
            proposal.origin_class.as_str(),
            requested_by,
            to_i64(proposal.requested_by.writer_epoch.0, "writer_epoch")?,
            i64::from(proposal.policy_version.0),
            proposal.idempotency_key,
            proposal.payload_fingerprint(),
            proposal.created_at.unix_millis(),
            now.unix_millis(),
            proposal.supersedes.map(|s| s.to_string()),
            derivation_json,
        ],
    )
    .map_err(map_sqlite)?;
    Ok(())
}

/// Serialize the derivation provenance of a proposal for its row. `None`
/// stays SQL `NULL`, not a JSON `null`.
fn derivation_json(proposal: &MutationProposal) -> Result<Option<String>, ContinuityError> {
    match &proposal.derivation {
        None => Ok(None),
        Some(derivation) => {
            serde_json::to_string(derivation)
                .map(Some)
                .map_err(|e| ContinuityError::Backend {
                    message: format!("serialize derivation: {e}"),
                })
        }
    }
}

fn insert_decision(
    tx: &Transaction<'_>,
    decision: &MutationDecision,
) -> Result<(), ContinuityError> {
    tx.execute(
        "INSERT INTO mutation_decisions(proposal_id, disposition, reason_code, detail, policy_version, decided_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            decision.proposal_id.to_string(),
            decision.disposition.as_str(),
            decision.reason_code.as_str(),
            decision.detail,
            i64::from(decision.policy_version.0),
            decision.decided_at.unix_millis(),
        ],
    )
    .map_err(map_sqlite)?;
    Ok(())
}

pub(crate) fn insert_audit(
    tx: &Transaction<'_>,
    store: &SqliteStore,
    individual_id: IndividualId,
    kind: AuditKind,
    refs: (Option<CommitId>, Option<ProposalId>),
    payload: serde_json::Value,
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    let (commit_id, proposal_id) = refs;
    let audit_event_id = AuditEventId::generate(store.ids());
    tx.execute(
        "INSERT INTO audit_events(audit_event_id, individual_id, kind, commit_id, proposal_id, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            audit_event_id.to_string(),
            individual_id.to_string(),
            kind.as_str(),
            commit_id.map(|c| c.to_string()),
            proposal_id.map(|p| p.to_string()),
            payload.to_string(),
            now.unix_millis(),
        ],
    )
    .map_err(map_sqlite)?;
    Ok(())
}

/// Record proposal + non-accepting decision + audit inside `tx`.
fn record_rejection_in(
    tx: &Transaction<'_>,
    store: &SqliteStore,
    proposal: &MutationProposal,
    decision: &MutationDecision,
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    insert_proposal(tx, proposal, now)?;
    insert_decision(tx, decision)?;
    insert_audit(
        tx,
        store,
        proposal.individual_id,
        AuditKind::MutationProposed,
        (None, Some(proposal.proposal_id)),
        proposed_payload(proposal),
        now,
    )?;
    insert_audit(
        tx,
        store,
        proposal.individual_id,
        AuditKind::MutationRejected,
        (None, Some(proposal.proposal_id)),
        serde_json::json!({
            "disposition": decision.disposition,
            "reason_code": decision.reason_code,
            "detail": decision.detail,
            "policy_version": decision.policy_version,
        }),
        now,
    )?;
    // A stale write is quarantined, not silently dropped (phase-3 W15): the
    // proposal, its decision and this audit all stay durable for inspection.
    if matches!(
        decision.reason_code,
        ReasonCode::StaleWriterEpoch | ReasonCode::StalePredecessor
    ) {
        insert_audit(
            tx,
            store,
            proposal.individual_id,
            AuditKind::StaleWriteQuarantined,
            (None, Some(proposal.proposal_id)),
            serde_json::json!({
                "reason_code": decision.reason_code,
                "expected_head": proposal.expected_head,
                "requested_by": proposal.requested_by,
            }),
            now,
        )?;
    }
    Ok(())
}

fn proposed_payload(proposal: &MutationProposal) -> serde_json::Value {
    serde_json::json!({
        "domain": proposal.domain,
        "operation": proposal.operation,
        "subject_key": proposal.subject_key,
        "expected_head": proposal.expected_head,
        "evidence_refs": proposal.evidence_refs,
        "supersedes": proposal.supersedes,
        "origin_class": proposal.origin_class,
        "requested_by": proposal.requested_by,
        "policy_version": proposal.policy_version,
        "idempotency_key": proposal.idempotency_key,
    })
}

impl SqliteStore {
    fn begin(conn: &mut Connection) -> Result<Transaction<'_>, ContinuityError> {
        conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)
    }
}

impl ContinuityStore for SqliteStore {
    fn create_individual(
        &self,
        request: NewIndividual,
    ) -> Result<IndividualBootstrap, ContinuityError> {
        if request.individual_id.is_nil()
            || request.root_commit_id.is_nil()
            || request.node_id.is_nil()
            || request.boot_id.is_nil()
        {
            return Err(ContinuityError::InvalidProposal {
                reason: "new individual has a nil id".to_owned(),
            });
        }
        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;

        if read_head_row(&tx, request.individual_id)?.is_some() {
            return Err(ContinuityError::IndividualAlreadyExists(
                request.individual_id,
            ));
        }

        let individual = request.individual_id.to_string();
        let root = request.root_commit_id.to_string();
        let epoch = WriterEpoch::INITIAL;
        tx.execute(
            "INSERT INTO individuals(individual_id, root_commit_id, current_writer_epoch, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![individual, root, to_i64(epoch.0, "writer_epoch")?, now.unix_millis()],
        )
        .map_err(map_sqlite)?;
        tx.execute(
            "INSERT INTO writer_epochs(individual_id, writer_epoch, node_id, boot_id, claimed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                individual,
                to_i64(epoch.0, "writer_epoch")?,
                request.node_id.to_string(),
                request.boot_id.to_string(),
                now.unix_millis()
            ],
        )
        .map_err(map_sqlite)?;
        tx.execute(
            "INSERT INTO canonical_commits(commit_id, individual_id, generation, predecessor_commit_id, proposal_id, created_at)
             VALUES (?1, ?2, 0, NULL, NULL, ?3)",
            params![root, individual, now.unix_millis()],
        )
        .map_err(map_sqlite)?;
        tx.execute(
            "INSERT INTO continuity_heads(individual_id, commit_id, generation, updated_at)
             VALUES (?1, ?2, 0, ?3)",
            params![individual, root, now.unix_millis()],
        )
        .map_err(map_sqlite)?;

        let writer = WriterIdentity {
            node_id: request.node_id,
            boot_id: request.boot_id,
            writer_epoch: epoch,
        };
        insert_audit(
            &tx,
            self,
            request.individual_id,
            AuditKind::IndividualCreated,
            (Some(request.root_commit_id), None),
            serde_json::json!({ "root_commit_id": request.root_commit_id, "writer": writer }),
            now,
        )?;
        insert_audit(
            &tx,
            self,
            request.individual_id,
            AuditKind::WriterEpochClaimed,
            (None, None),
            serde_json::json!({ "writer": writer, "previous_epoch": null }),
            now,
        )?;
        tx.commit().map_err(map_sqlite)?;

        Ok(IndividualBootstrap {
            individual: Individual {
                individual_id: request.individual_id,
                root_commit_id: request.root_commit_id,
                created_at: now,
            },
            head: ContinuityHead {
                individual_id: request.individual_id,
                commit_id: request.root_commit_id,
                generation: Generation::ROOT,
                writer_epoch: epoch,
                updated_at: now,
            },
            writer,
        })
    }

    fn load_head(&self, individual_id: IndividualId) -> Result<ContinuityHead, ContinuityError> {
        let conn = self.conn()?;
        let Some(head) = read_head_row(&conn, individual_id)? else {
            return Err(ContinuityError::IndividualNotFound(individual_id));
        };

        // Recovery validation: the head must point at a commit of this
        // individual with the same generation, and no commit may lie beyond it.
        let commit: Option<(String, i64)> = conn
            .query_row(
                "SELECT individual_id, generation FROM canonical_commits WHERE commit_id = ?1",
                params![head.commit_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite)?;
        match commit {
            None => {
                return Err(corrupt(format!(
                    "head commit {} is missing",
                    head.commit_id
                )));
            }
            Some((owner, generation)) => {
                if owner != individual_id.to_string() {
                    return Err(corrupt(format!(
                        "head commit {} belongs to {owner}",
                        head.commit_id
                    )));
                }
                if from_i64(generation, "canonical_commits.generation")? != head.generation.0 {
                    return Err(corrupt(format!(
                        "head generation {} disagrees with commit generation {generation}",
                        head.generation
                    )));
                }
            }
        }
        let max_generation: i64 = conn
            .query_row(
                "SELECT MAX(generation) FROM canonical_commits WHERE individual_id = ?1",
                params![individual_id.to_string()],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;
        if from_i64(max_generation, "canonical_commits.generation")? != head.generation.0 {
            return Err(corrupt(format!(
                "commit generation {max_generation} exists beyond head {}",
                head.generation
            )));
        }

        Ok(ContinuityHead {
            individual_id,
            commit_id: head.commit_id,
            generation: head.generation,
            writer_epoch: head.writer_epoch,
            updated_at: head.updated_at,
        })
    }

    fn claim_writer_epoch(
        &self,
        individual_id: IndividualId,
        node_id: NodeId,
        boot_id: BootId,
    ) -> Result<WriterIdentity, ContinuityError> {
        if node_id.is_nil() || boot_id.is_nil() {
            return Err(ContinuityError::InvalidProposal {
                reason: "writer claim has a nil node_id or boot_id".to_owned(),
            });
        }
        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;
        let Some(head) = read_head_row(&tx, individual_id)? else {
            return Err(ContinuityError::IndividualNotFound(individual_id));
        };
        let next = head.writer_epoch.next();
        let changed = tx
            .execute(
                "UPDATE individuals SET current_writer_epoch = ?2
                 WHERE individual_id = ?1 AND current_writer_epoch = ?3",
                params![
                    individual_id.to_string(),
                    to_i64(next.0, "writer_epoch")?,
                    to_i64(head.writer_epoch.0, "writer_epoch")?
                ],
            )
            .map_err(map_sqlite)?;
        if changed != 1 {
            return Err(corrupt(
                "writer epoch changed inside an immediate transaction",
            ));
        }
        tx.execute(
            "INSERT INTO writer_epochs(individual_id, writer_epoch, node_id, boot_id, claimed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                individual_id.to_string(),
                to_i64(next.0, "writer_epoch")?,
                node_id.to_string(),
                boot_id.to_string(),
                now.unix_millis()
            ],
        )
        .map_err(map_sqlite)?;
        let writer = WriterIdentity {
            node_id,
            boot_id,
            writer_epoch: next,
        };
        insert_audit(
            &tx,
            self,
            individual_id,
            AuditKind::WriterEpochClaimed,
            (None, None),
            serde_json::json!({ "writer": writer, "previous_epoch": head.writer_epoch }),
            now,
        )?;
        tx.commit().map_err(map_sqlite)?;
        Ok(writer)
    }

    fn find_receipt(
        &self,
        proposal_id: ProposalId,
    ) -> Result<Option<ActivationReceipt>, ContinuityError> {
        let conn = self.conn()?;
        find_receipt_in(&conn, proposal_id)
    }

    fn find_decision(
        &self,
        proposal_id: ProposalId,
    ) -> Result<Option<MutationDecision>, ContinuityError> {
        let conn = self.conn()?;
        find_decision_in(&conn, proposal_id)
    }

    fn activate(
        &self,
        proposal: &MutationProposal,
        decision: &MutationDecision,
    ) -> Result<ActivationOutcome, ContinuityError> {
        if decision.disposition != Disposition::Accept {
            return Err(ContinuityError::DecisionNotAccepting(decision.disposition));
        }
        if decision.proposal_id != proposal.proposal_id {
            return Err(ContinuityError::InvalidProposal {
                reason: "decision does not belong to this proposal".to_owned(),
            });
        }
        proposal
            .validate_structure()
            .map_err(|reason| ContinuityError::InvalidProposal { reason })?;

        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;
        self.failpoint(Failpoint::AfterBegin)?;

        // Idempotency: same proposal, or same logical mutation under another ID.
        if let Some(receipt) = find_receipt_in(&tx, proposal.proposal_id)? {
            return Ok(ActivationOutcome::AlreadyActivated(receipt));
        }
        if let Some(recorded) = find_decision_in(&tx, proposal.proposal_id)? {
            return Ok(ActivationOutcome::Rejected(recorded));
        }
        if let Some((receipt, fingerprint)) =
            find_receipt_by_key_in(&tx, proposal.individual_id, &proposal.idempotency_key)?
        {
            if fingerprint == proposal.payload_fingerprint() {
                return Ok(ActivationOutcome::AlreadyActivated(receipt));
            }
            let rejection = MutationDecision::reject(
                proposal,
                ReasonCode::DuplicateProposalPayloadMismatch,
                format!(
                    "idempotency key {:?} was already activated as {} with different content",
                    proposal.idempotency_key, receipt.proposal_id
                ),
                decision.policy_version,
                now,
            );
            record_rejection_in(&tx, self, proposal, &rejection, now)?;
            tx.commit().map_err(map_sqlite)?;
            return Ok(ActivationOutcome::Rejected(rejection));
        }

        // Re-read head and writer fence under the write lock.
        let Some(head) = read_head_row(&tx, proposal.individual_id)? else {
            return Err(ContinuityError::IndividualNotFound(proposal.individual_id));
        };
        let current = ExpectedHead {
            commit_id: head.commit_id,
            generation: head.generation,
        };
        // A gracefully released epoch is fenced even though the numeric epoch
        // has not moved: the handover must not double-write (phase-3 W15).
        let released_at: Option<i64> = match tx.query_row(
            "SELECT released_at FROM writer_epochs
             WHERE individual_id = ?1 AND writer_epoch = ?2",
            params![
                proposal.individual_id.to_string(),
                to_i64(head.writer_epoch.0, "writer_epoch")?
            ],
            |r| r.get::<_, Option<i64>>(0),
        ) {
            Ok(released_at) => released_at,
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(map_sqlite(e)),
        };
        let fence_rejection = if proposal.requested_by.writer_epoch != head.writer_epoch {
            Some((
                ReasonCode::StaleWriterEpoch,
                format!(
                    "writer {} is fenced; current is {}",
                    proposal.requested_by.writer_epoch, head.writer_epoch
                ),
            ))
        } else if released_at.is_some() {
            Some((
                ReasonCode::StaleWriterEpoch,
                format!(
                    "writer {} released its epoch; claim a fresh one to write again",
                    proposal.requested_by.writer_epoch
                ),
            ))
        } else if proposal.expected_head != current {
            Some((
                ReasonCode::StalePredecessor,
                format!(
                    "expected {}@{} but head is {}@{}",
                    proposal.expected_head.commit_id,
                    proposal.expected_head.generation,
                    current.commit_id,
                    current.generation
                ),
            ))
        } else {
            None
        };
        if let Some((code, detail)) = fence_rejection {
            let rejection =
                MutationDecision::quarantine(proposal, code, detail, decision.policy_version, now);
            record_rejection_in(&tx, self, proposal, &rejection, now)?;
            tx.commit().map_err(map_sqlite)?;
            return Ok(ActivationOutcome::Rejected(rejection));
        }

        // Domain separation (and belief derivation) are re-checked under the
        // write lock: the policy read upstream facts outside this transaction,
        // and a decision must not be applied against state that moved since.
        if proposal.operation == MutationOperation::Derive {
            let upstream_targets = proposal
                .derivation
                .as_ref()
                .map(|derivation| {
                    derivation
                        .upstream_state_record_ids
                        .iter()
                        .map(|id| state_facts_in(&tx, *id))
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            if let Err(violation) = check_belief_derivation(proposal, &upstream_targets) {
                let rejection = MutationDecision::reject(
                    proposal,
                    violation.reason_code,
                    violation.detail,
                    decision.policy_version,
                    now,
                );
                record_rejection_in(&tx, self, proposal, &rejection, now)?;
                tx.commit().map_err(map_sqlite)?;
                return Ok(ActivationOutcome::Rejected(rejection));
            }
        } else {
            let separation = SeparationContext {
                evidence: facts_in(&tx, &proposal.evidence_refs)?,
                supersedes_target: proposal
                    .supersedes
                    .map(|id| state_facts_in(&tx, id))
                    .transpose()?
                    .flatten(),
            };
            if let Err(violation) = check_domain_separation(proposal, &separation) {
                let rejection = MutationDecision::reject(
                    proposal,
                    violation.reason_code,
                    violation.detail,
                    decision.policy_version,
                    now,
                );
                record_rejection_in(&tx, self, proposal, &rejection, now)?;
                tx.commit().map_err(map_sqlite)?;
                return Ok(ActivationOutcome::Rejected(rejection));
            }
        }

        // A retention decision is re-derived from the live lineage under the
        // write lock. A closure that changed since the policy read it is
        // rejected, never partially applied.
        let verified_retention = if proposal.operation == MutationOperation::Expire {
            match crate::retention::verify_retention_in(&tx, proposal.individual_id, proposal, now)
            {
                Ok(verified) => Some(verified),
                Err((code, detail)) => {
                    let rejection = MutationDecision::reject(
                        proposal,
                        code,
                        detail,
                        decision.policy_version,
                        now,
                    );
                    record_rejection_in(&tx, self, proposal, &rejection, now)?;
                    tx.commit().map_err(map_sqlite)?;
                    return Ok(ActivationOutcome::Rejected(rejection));
                }
            }
        } else {
            None
        };

        insert_proposal(&tx, proposal, now)?;
        self.failpoint(Failpoint::AfterProposalInsert)?;
        insert_decision(&tx, decision)?;

        let commit_id = CommitId::generate(self.ids());
        let generation = head.generation.next();
        let receipt_id = ReceiptId::generate(self.ids());

        // Derived state. The FK to the commit row is DEFERRED, so the record
        // can name the commit that is written a few statements below.
        let state_record_id = if let Some(verified) = &verified_retention {
            let applied = crate::retention::apply_retention_in(
                &tx,
                proposal.individual_id,
                proposal,
                verified,
                commit_id,
                receipt_id,
                now,
            )?;
            insert_audit(
                &tx,
                self,
                proposal.individual_id,
                AuditKind::RetentionEnforced,
                (Some(commit_id), Some(proposal.proposal_id)),
                serde_json::json!({
                    "retention_class": verified.decision.retention_class,
                    "reason": verified.decision.reason,
                    "cutoff": verified.decision.cutoff,
                    "policy_version": proposal.policy_version,
                    "targets": verified.decision.targets,
                    "closure": verified.decision.closure,
                    "deleted_evidence": applied.deleted,
                    "invalidated_state_records": applied.invalidated_state_records,
                    "scrubbed_state_records": applied.scrubbed_state_records,
                    "lineage_receipts": applied.lineage_receipts,
                    "deletion_receipt_id": receipt_id,
                    "purged_index_rows": applied.purged_index_rows,
                    "quarantined_c0_proposals": applied.quarantined_c0_proposals,
                }),
                now,
            )?;
            None
        } else {
            let state_record_id = MemoryId::generate(self.ids());
            insert_state_record(
                &tx,
                state_record_id,
                proposal.individual_id,
                proposal.domain,
                proposal.subject_key.as_deref(),
                state_kind(proposal.operation),
                &proposal.candidate,
                commit_id,
                proposal.supersedes,
                &proposal.evidence_refs,
                now,
            )?;
            // An autonomous self change is audited for every application,
            // rollback or not: this audit ledger is what the policy later
            // reads back as its rate/magnitude window (W14).
            if proposal.domain == MutationDomain::SelfModel {
                let typed =
                    serde_json::from_value::<kamimusuhi_core::self_model::SelfModelCandidate>(
                        proposal.candidate.clone(),
                    )
                    .ok();
                let rollback = typed.as_ref().is_some_and(|t| t.rollback);
                insert_audit(
                    &tx,
                    self,
                    proposal.individual_id,
                    AuditKind::SelfMutationApplied,
                    (Some(commit_id), Some(proposal.proposal_id)),
                    serde_json::json!({
                        "state_record_id": state_record_id,
                        "field": typed.as_ref().map(|t| t.field.clone()).unwrap_or_default(),
                        "key": typed.as_ref().and_then(|t| t.key.clone()),
                        "magnitude": typed.as_ref().map(|t| t.magnitude).unwrap_or(0),
                        "rollback": rollback,
                    }),
                    now,
                )?;
                if rollback {
                    insert_audit(
                        &tx,
                        self,
                        proposal.individual_id,
                        AuditKind::SelfMutationRolledBack,
                        (Some(commit_id), Some(proposal.proposal_id)),
                        serde_json::json!({
                            "superseded_state_record_id": proposal.supersedes,
                            "replacement_state_record_id": state_record_id,
                            "restored_state_record_id":
                                typed.as_ref().and_then(|t| t.restored_state_record_id),
                        }),
                        now,
                    )?;
                }
            }
            // A belief's derivation provenance is durable: the edges are
            // written in the same transaction as the record, so a belief is
            // never committed without its upstream links.
            if let Some(derivation) = &proposal.derivation {
                insert_derivations(&tx, state_record_id, derivation, now)?;
                insert_audit(
                    &tx,
                    self,
                    proposal.individual_id,
                    AuditKind::BeliefDerived,
                    (Some(commit_id), Some(proposal.proposal_id)),
                    serde_json::json!({
                        "belief_state_record_id": state_record_id,
                        "rule": derivation.rule,
                        "upstream_state_record_ids": derivation.upstream_state_record_ids,
                    }),
                    now,
                )?;
            }
            if let Some(target) = proposal.supersedes {
                mark_superseded(&tx, target, state_record_id)?;
                insert_audit(
                    &tx,
                    self,
                    proposal.individual_id,
                    AuditKind::StateSuperseded,
                    (Some(commit_id), Some(proposal.proposal_id)),
                    serde_json::json!({
                        "reason": "explicit_correction",
                        "superseded_state_record_id": target,
                        "replacement_state_record_id": state_record_id,
                    }),
                    now,
                )?;
                // Belief propagation: superseding an upstream must not leave a
                // belief that derived from it silently standing (W12).
                let downstream = invalidate_belief_closure(&tx, proposal.individual_id, &[target])?;
                if !downstream.is_empty() {
                    insert_audit(
                        &tx,
                        self,
                        proposal.individual_id,
                        AuditKind::StateSuperseded,
                        (Some(commit_id), Some(proposal.proposal_id)),
                        serde_json::json!({
                            "reason": "upstream_state_superseded",
                            "superseded_state_record_id": target,
                            "invalidated_belief_state_record_ids": downstream,
                        }),
                        now,
                    )?;
                }
            }
            // Correcting a source takes what rested on it out of the current
            // view instead of leaving it standing as an independent fact
            // (audit A03).
            let corrected = corrected_by(&tx, &proposal.evidence_refs)?;
            if !corrected.is_empty() {
                let invalidated = invalidate_records_rooted_in(
                    &tx,
                    proposal.individual_id,
                    &corrected,
                    Some(state_record_id),
                )?;
                if !invalidated.is_empty() {
                    // Belief propagation: beliefs that derive from the
                    // invalidated records are invalidated in the same commit
                    // (W12).
                    let downstream =
                        invalidate_belief_closure(&tx, proposal.individual_id, &invalidated)?;
                    insert_audit(
                        &tx,
                        self,
                        proposal.individual_id,
                        AuditKind::StateSuperseded,
                        (Some(commit_id), Some(proposal.proposal_id)),
                        serde_json::json!({
                            "reason": "supporting_evidence_corrected",
                            "corrected_evidence": corrected,
                            "invalidated_state_record_ids": invalidated,
                            "invalidated_belief_state_record_ids": downstream,
                        }),
                        now,
                    )?;
                }
            }
            Some(state_record_id)
        };
        self.failpoint(Failpoint::AfterStateInsert)?;

        tx.execute(
            "INSERT INTO canonical_commits(commit_id, individual_id, generation, predecessor_commit_id, proposal_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                commit_id.to_string(),
                proposal.individual_id.to_string(),
                to_i64(generation.0, "generation")?,
                head.commit_id.to_string(),
                proposal.proposal_id.to_string(),
                now.unix_millis(),
            ],
        )
        .map_err(map_sqlite)?;
        self.failpoint(Failpoint::AfterCommitRecordInsert)?;

        let moved = tx
            .execute(
                "UPDATE continuity_heads SET commit_id = ?2, generation = ?3, updated_at = ?4
                 WHERE individual_id = ?1 AND commit_id = ?5 AND generation = ?6",
                params![
                    proposal.individual_id.to_string(),
                    commit_id.to_string(),
                    to_i64(generation.0, "generation")?,
                    now.unix_millis(),
                    head.commit_id.to_string(),
                    to_i64(head.generation.0, "generation")?,
                ],
            )
            .map_err(map_sqlite)?;
        if moved != 1 {
            return Err(corrupt(
                "continuity head changed inside an immediate transaction",
            ));
        }
        self.failpoint(Failpoint::AfterHeadUpdate)?;

        let receipt = ActivationReceipt {
            receipt_id,
            individual_id: proposal.individual_id,
            proposal_id: proposal.proposal_id,
            commit_id,
            predecessor_commit_id: head.commit_id,
            generation,
            created_at: now,
        };
        tx.execute(
            &format!(
                "INSERT INTO activation_receipts({RECEIPT_COLUMNS}, idempotency_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            params![
                receipt.receipt_id.to_string(),
                receipt.individual_id.to_string(),
                receipt.proposal_id.to_string(),
                receipt.commit_id.to_string(),
                receipt.predecessor_commit_id.to_string(),
                to_i64(receipt.generation.0, "generation")?,
                receipt.created_at.unix_millis(),
                proposal.idempotency_key,
            ],
        )
        .map_err(map_sqlite)?;
        self.failpoint(Failpoint::AfterReceiptInsert)?;

        insert_audit(
            &tx,
            self,
            proposal.individual_id,
            AuditKind::MutationProposed,
            (None, Some(proposal.proposal_id)),
            proposed_payload(proposal),
            now,
        )?;
        insert_audit(
            &tx,
            self,
            proposal.individual_id,
            AuditKind::ContinuityActivated,
            (Some(commit_id), Some(proposal.proposal_id)),
            serde_json::json!({
                "receipt_id": receipt.receipt_id,
                "state_record_id": state_record_id,
                "predecessor_commit_id": receipt.predecessor_commit_id,
                "generation": receipt.generation,
                "policy_version": decision.policy_version,
                "reason_code": decision.reason_code,
            }),
            now,
        )?;

        tx.commit().map_err(map_sqlite)?;
        // The transition is durable from here; losing the ack must not lose it.
        self.failpoint(Failpoint::AfterSqlCommitBeforeAck)?;
        Ok(ActivationOutcome::Activated(receipt))
    }

    fn record_rejection(
        &self,
        proposal: &MutationProposal,
        decision: &MutationDecision,
    ) -> Result<(), ContinuityError> {
        if decision.disposition == Disposition::Accept {
            return Err(ContinuityError::InvalidProposal {
                reason: "record_rejection called with an accepting decision".to_owned(),
            });
        }
        if decision.proposal_id != proposal.proposal_id {
            return Err(ContinuityError::InvalidProposal {
                reason: "decision does not belong to this proposal".to_owned(),
            });
        }
        proposal
            .validate_structure()
            .map_err(|reason| ContinuityError::InvalidProposal { reason })?;
        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;
        if find_receipt_in(&tx, proposal.proposal_id)?.is_some() {
            return Err(ContinuityError::InvalidProposal {
                reason: "proposal was already activated".to_owned(),
            });
        }
        if let Some(recorded) = find_decision_in(&tx, proposal.proposal_id)? {
            if recorded == *decision {
                return Ok(());
            }
            return Err(ContinuityError::InvalidProposal {
                reason: "proposal already has a different durable decision".to_owned(),
            });
        }
        if read_head_row(&tx, proposal.individual_id)?.is_none() {
            return Err(ContinuityError::IndividualNotFound(proposal.individual_id));
        }
        record_rejection_in(&tx, self, proposal, decision, now)?;
        tx.commit().map_err(map_sqlite)
    }

    fn individuals(&self) -> Result<Vec<Individual>, ContinuityError> {
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT individual_id, root_commit_id, created_at
                 FROM individuals ORDER BY created_at, individual_id",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        rows.into_iter()
            .map(|(individual_id, root_commit_id, created_at)| {
                Ok(Individual {
                    individual_id: parse("individuals.individual_id", &individual_id)?,
                    root_commit_id: parse("individuals.root_commit_id", &root_commit_id)?,
                    created_at: ts(created_at),
                })
            })
            .collect()
    }

    fn commits(
        &self,
        individual_id: IndividualId,
    ) -> Result<Vec<CanonicalCommit>, ContinuityError> {
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT commit_id, generation, predecessor_commit_id, proposal_id, created_at
                 FROM canonical_commits WHERE individual_id = ?1 ORDER BY generation",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![individual_id.to_string()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        rows.into_iter()
            .map(
                |(commit_id, generation, predecessor, proposal, created_at)| {
                    Ok(CanonicalCommit {
                        commit_id: parse("canonical_commits.commit_id", &commit_id)?,
                        individual_id,
                        generation: Generation(from_i64(
                            generation,
                            "canonical_commits.generation",
                        )?),
                        predecessor_commit_id: parse_opt(
                            "canonical_commits.predecessor_commit_id",
                            predecessor,
                        )?,
                        proposal_id: parse_opt("canonical_commits.proposal_id", proposal)?,
                        created_at: ts(created_at),
                    })
                },
            )
            .collect()
    }

    fn audit_events(
        &self,
        individual_id: IndividualId,
    ) -> Result<Vec<AuditEvent>, ContinuityError> {
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT audit_event_id, kind, commit_id, proposal_id, payload_json, created_at
                 FROM audit_events WHERE individual_id = ?1 ORDER BY audit_seq",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![individual_id.to_string()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        rows.into_iter()
            .map(|(id, kind, commit, proposal, payload, created_at)| {
                Ok(AuditEvent {
                    audit_event_id: parse("audit_events.audit_event_id", &id)?,
                    individual_id,
                    kind: parse("audit_events.kind", &kind)?,
                    commit_id: parse_opt("audit_events.commit_id", commit)?,
                    proposal_id: parse_opt("audit_events.proposal_id", proposal)?,
                    payload: serde_json::from_str(&payload)
                        .map_err(|e| corrupt(format!("audit payload is not JSON: {e}")))?,
                    created_at: ts(created_at),
                })
            })
            .collect()
    }

    fn policy_history(
        &self,
        individual_id: IndividualId,
    ) -> Result<Option<kamimusuhi_core::self_model::PolicyHistory>, ContinuityError> {
        use kamimusuhi_core::self_model::{SelfModelCandidate, SelfModelEntry};

        let conn = self.conn()?;
        let individual = individual_id.to_string();

        // Current self entries: every active self-domain record carries a
        // typed SelfModelCandidate payload (the policy enforced that on the
        // way in), so a row that no longer parses is corrupt state and the
        // ledger refuses to answer.
        let mut stmt = conn
            .prepare(
                "SELECT state_record_id, payload_json FROM state_records
                 WHERE individual_id = ?1 AND domain = 'self' AND lifecycle_state = 'active'
                 ORDER BY created_at, state_record_id",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![individual], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        let mut self_entries = Vec::new();
        for (id, payload) in rows {
            let state_record_id = parse("state_records.state_record_id", &id)?;
            let candidate: SelfModelCandidate = serde_json::from_str(&payload).map_err(|e| {
                corrupt(format!(
                    "self record {state_record_id} payload is not a typed self change: {e}"
                ))
            })?;
            self_entries.push(SelfModelEntry {
                state_record_id,
                field: candidate.field,
                key: candidate.key,
                value: candidate.value,
                rollback: candidate.rollback,
            });
        }

        // Prior applications come from the audit ledger, newest last. The
        // magnitude is what the audited application declared.
        let mut stmt = conn
            .prepare(
                "SELECT proposal_id, payload_json, created_at FROM audit_events
                 WHERE individual_id = ?1 AND kind = 'self.mutation_applied'
                 ORDER BY audit_seq",
            )
            .map_err(map_sqlite)?;
        let rows = stmt
            .query_map(params![individual], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        let mut self_applications = Vec::new();
        for (proposal, payload, created_at) in rows {
            let proposal_id = parse("audit_events.proposal_id", &proposal)?;
            let payload: serde_json::Value = serde_json::from_str(&payload)
                .map_err(|e| corrupt(format!("self ledger payload is not JSON: {e}")))?;
            let state_record_id = parse(
                "self.mutation_applied.state_record_id",
                payload["state_record_id"].as_str().unwrap_or_default(),
            )?;
            let magnitude = payload["magnitude"].as_u64().unwrap_or(0) as u32;
            self_applications.push(kamimusuhi_core::self_model::SelfMutationApplication {
                proposal_id,
                state_record_id,
                field: payload["field"].as_str().unwrap_or_default().to_owned(),
                key: payload["key"].as_str().map(str::to_owned),
                magnitude,
                applied_at: ts(created_at),
            });
        }

        // Dream-labelled memory beliefs that are still current.
        let dream_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM state_records
                 WHERE individual_id = ?1 AND domain IN ('episodic', 'relationship')
                   AND lifecycle_state = 'active'
                   AND json_extract(payload_json, '$.origin_class') = 'dream'",
                params![individual],
                |r| r.get(0),
            )
            .map_err(map_sqlite)?;

        Ok(Some(kamimusuhi_core::self_model::history_from_parts(
            self_entries,
            self_applications,
            dream_count.try_into().unwrap_or(usize::MAX),
        )))
    }

    fn release_writer_epoch(
        &self,
        individual_id: IndividualId,
        writer: WriterIdentity,
    ) -> Result<(), ContinuityError> {
        if writer.node_id.is_nil() || writer.boot_id.is_nil() {
            return Err(ContinuityError::InvalidProposal {
                reason: "writer release has a nil node_id or boot_id".to_owned(),
            });
        }
        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;
        let Some(head) = read_head_row(&tx, individual_id)? else {
            return Err(ContinuityError::IndividualNotFound(individual_id));
        };
        if writer.writer_epoch != head.writer_epoch {
            return Err(ContinuityError::InvalidProposal {
                reason: format!(
                    "writer holds epoch {} but the head epoch is {}; releasing would fence \
                     a writer that is not current",
                    writer.writer_epoch, head.writer_epoch
                ),
            });
        }
        let released = tx
            .execute(
                "UPDATE writer_epochs SET released_at = ?3
                 WHERE individual_id = ?1 AND writer_epoch = ?2 AND released_at IS NULL",
                params![
                    individual_id.to_string(),
                    to_i64(writer.writer_epoch.0, "writer_epoch")?,
                    now.unix_millis()
                ],
            )
            .map_err(map_sqlite)?;
        if released != 1 {
            return Err(corrupt("writer epoch release changed no row"));
        }
        insert_audit(
            &tx,
            self,
            individual_id,
            AuditKind::WriterEpochReleased,
            (None, None),
            serde_json::json!({
                "writer": writer,
                "released_epoch": writer.writer_epoch,
            }),
            now,
        )?;
        tx.commit().map_err(map_sqlite)?;
        Ok(())
    }

    fn export_lineage(
        &self,
        individual_id: IndividualId,
    ) -> Result<LineageExport, ContinuityError> {
        let head = self.load_head(individual_id)?;
        let commits = self.commits(individual_id)?;
        let conn = self.conn()?;
        let mut receipts = Vec::with_capacity(commits.len().saturating_sub(1));
        let mut proposals = Vec::with_capacity(commits.len().saturating_sub(1));
        let mut decisions = Vec::with_capacity(commits.len().saturating_sub(1));
        for commit in commits.iter().skip(1) {
            let proposal_id = commit.proposal_id.ok_or_else(|| {
                corrupt(format!(
                    "commit {} at generation {} carries no proposal",
                    commit.commit_id, commit.generation
                ))
            })?;
            receipts.push(find_receipt_in(&conn, proposal_id)?.ok_or_else(|| {
                corrupt(format!(
                    "commit {} has no activation receipt",
                    commit.commit_id
                ))
            })?);
            proposals.push(read_proposal_in(&conn, proposal_id)?);
            decisions.push(
                find_decision_in(&conn, proposal_id)?
                    .ok_or_else(|| corrupt(format!("proposal {proposal_id} has no decision")))?,
            );
        }
        Ok(LineageExport {
            head,
            commits,
            receipts,
            proposals,
            decisions,
        })
    }

    fn adopt_lineage(&self, export: &LineageExport) -> Result<LineageAdoption, ContinuityError> {
        validate_remote_lineage(export)?;
        let now = self.clock().now_utc();
        let mut conn = self.conn()?;
        let tx = Self::begin(&mut conn)?;
        let adoption = adopt_lineage_in(&tx, self, export, now)?;
        tx.commit().map_err(map_sqlite)?;
        Ok(adoption)
    }

    fn quarantined_proposals(
        &self,
        individual_id: IndividualId,
    ) -> Result<Vec<(MutationProposal, MutationDecision)>, ContinuityError> {
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT p.proposal_id FROM mutation_proposals p
                 JOIN mutation_decisions d ON d.proposal_id = p.proposal_id
                 WHERE p.individual_id = ?1 AND d.disposition = 'quarantine'
                 ORDER BY p.recorded_at, p.proposal_id",
            )
            .map_err(map_sqlite)?;
        let ids = stmt
            .query_map(params![individual_id.to_string()], |r| {
                r.get::<_, String>(0)
            })
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        let mut quarantined = Vec::with_capacity(ids.len());
        for id in ids {
            let proposal_id = parse("mutation_proposals.proposal_id", &id)?;
            let proposal = read_proposal_in(&conn, proposal_id)?;
            let decision = find_decision_in(&conn, proposal_id)?.ok_or_else(|| {
                corrupt(format!(
                    "quarantined proposal {proposal_id} has no decision"
                ))
            })?;
            quarantined.push((proposal, decision));
        }
        Ok(quarantined)
    }
}

/// Read one proposal row back into its typed form. `derivation_json` is
/// authoritative for rows written since v11; older rows fall back to the
/// derivation graph (order normalised, best-effort).
/// The flat column tuple `read_proposal_in` pulls out of
/// `mutation_proposals` (17 columns, kept in one place for clippy).
type ProposalRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    i64,
    String,
    String,
    String,
    i64,
    i64,
    String,
    i64,
    Option<String>,
    Option<String>,
);

/// Read one proposal row back. `derivation_json` is authoritative for rows
/// written since v11; older rows fall back to the derivation graph (order
/// normalised, best-effort).
fn read_proposal_in(
    conn: &Connection,
    proposal_id: ProposalId,
) -> Result<MutationProposal, ContinuityError> {
    let row: Option<ProposalRow> = conn
        .query_row(
            "SELECT proposal_id, individual_id, domain, operation, subject_key, candidate_json,
                    expected_commit_id, expected_generation, evidence_refs_json, origin_class,
                    requested_by_json, writer_epoch, policy_version, idempotency_key,
                    created_at, supersedes_state_record_id, derivation_json
             FROM mutation_proposals WHERE proposal_id = ?1",
            params![proposal_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                ))
            },
        )
        .optional()
        .map_err(map_sqlite)?;
    let Some((
        proposal_id,
        individual_id,
        domain,
        operation,
        subject_key,
        candidate_json,
        expected_commit_id,
        expected_generation,
        evidence_refs_json,
        origin_class,
        requested_by_json,
        _writer_epoch,
        policy_version,
        idempotency_key,
        created_at,
        supersedes,
        derivation_json,
    )) = row
    else {
        return Err(corrupt(format!("proposal {proposal_id} is missing")));
    };
    let proposal_id = parse("mutation_proposals.proposal_id", &proposal_id)?;
    let candidate: serde_json::Value = serde_json::from_str(&candidate_json)
        .map_err(|e| corrupt(format!("proposal {proposal_id} candidate is not JSON: {e}")))?;
    let evidence_refs: Vec<EvidenceId> = serde_json::from_str(&evidence_refs_json)
        .map_err(|e| corrupt(format!("proposal {proposal_id} evidence refs: {e}")))?;
    let requested_by: WriterIdentity = serde_json::from_str(&requested_by_json)
        .map_err(|e| corrupt(format!("proposal {proposal_id} requested_by: {e}")))?;
    let derivation = match (derivation_json, operation.as_str()) {
        (Some(text), _) => Some(serde_json::from_str(&text).map_err(|e| {
            corrupt(format!(
                "proposal {proposal_id} derivation is not typed: {e}"
            ))
        })?),
        (None, "derive") => Some(derivation_from_graph_in(conn, proposal_id)?),
        (None, _) => None,
    };
    Ok(MutationProposal {
        proposal_id,
        individual_id: parse("mutation_proposals.individual_id", &individual_id)?,
        domain: parse_str("mutation_proposals.domain", &domain)?,
        operation: parse_str("mutation_proposals.operation", &operation)?,
        subject_key,
        candidate,
        expected_head: ExpectedHead {
            commit_id: parse("mutation_proposals.expected_commit_id", &expected_commit_id)?,
            generation: Generation(from_i64(
                expected_generation,
                "mutation_proposals.expected_generation",
            )?),
        },
        evidence_refs,
        supersedes: parse_opt("mutation_proposals.supersedes_state_record_id", supersedes)?,
        origin_class: parse_str("mutation_proposals.origin_class", &origin_class)?,
        derivation,
        requested_by,
        policy_version: PolicyVersion(
            u32::try_from(policy_version)
                .map_err(|_| corrupt("mutation_proposals.policy_version is negative"))?,
        ),
        idempotency_key,
        created_at: ts(created_at),
    })
}

/// Parse an enum value through `FromStr`, naming the column on failure.
fn parse_str<T: FromStr>(field: &str, text: &str) -> Result<T, ContinuityError> {
    T::from_str(text).map_err(|_| corrupt(format!("{field} holds unknown vocabulary {text:?}")))
}

/// Best-effort reconstruction of a pre-v11 proposal's derivation provenance
/// from the durable derivation graph. Upstream ids come back in id order,
/// which may differ from the original citation order; that is why v11 stores
/// the provenance on the proposal row.
fn derivation_from_graph_in(
    conn: &Connection,
    proposal_id: ProposalId,
) -> Result<DerivationProvenance, ContinuityError> {
    let mut stmt = conn
        .prepare(
            "SELECT sd.rule, sd.upstream_state_record_id
             FROM canonical_commits c
             JOIN state_records sr ON sr.created_commit_id = c.commit_id
             JOIN state_derivations sd ON sd.derived_state_record_id = sr.state_record_id
             WHERE c.proposal_id = ?1
             ORDER BY sd.upstream_state_record_id",
        )
        .map_err(map_sqlite)?;
    let rows = stmt
        .query_map(params![proposal_id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(map_sqlite)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sqlite)?;
    if rows.is_empty() {
        return Err(corrupt(format!(
            "derive proposal {proposal_id} has neither a stored derivation nor graph edges"
        )));
    }
    let rule = parse_str::<DerivationRule>("state_derivations.rule", &rows[0].0)?;
    let mut upstream = Vec::with_capacity(rows.len());
    for (row_rule, upstream_id) in rows {
        if parse_str::<DerivationRule>("state_derivations.rule", &row_rule)? != rule {
            return Err(corrupt(format!(
                "derive proposal {proposal_id} has inconsistent graph rules"
            )));
        }
        upstream.push(parse(
            "state_derivations.upstream_state_record_id",
            &upstream_id,
        )?);
    }
    Ok(DerivationProvenance {
        rule,
        upstream_state_record_ids: upstream,
    })
}

/// The full commit chain of an individual, root first, read inside an open
/// transaction so adoption sees the lineage it will modify.
fn commits_in(
    conn: &Connection,
    individual_id: IndividualId,
) -> Result<Vec<CanonicalCommit>, ContinuityError> {
    let mut stmt = conn
        .prepare(
            "SELECT commit_id, generation, predecessor_commit_id, proposal_id, created_at
             FROM canonical_commits WHERE individual_id = ?1 ORDER BY generation",
        )
        .map_err(map_sqlite)?;
    let rows = stmt
        .query_map(params![individual_id.to_string()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(map_sqlite)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sqlite)?;
    rows.into_iter()
        .map(
            |(commit_id, generation, predecessor, proposal, created_at)| {
                Ok(CanonicalCommit {
                    commit_id: parse("canonical_commits.commit_id", &commit_id)?,
                    individual_id,
                    generation: Generation(from_i64(generation, "canonical_commits.generation")?),
                    predecessor_commit_id: parse_opt(
                        "canonical_commits.predecessor_commit_id",
                        predecessor,
                    )?,
                    proposal_id: parse_opt("canonical_commits.proposal_id", proposal)?,
                    created_at: ts(created_at),
                })
            },
        )
        .collect()
}

/// `(individual_id, ids)` as a `... IN (?,?,...)` clause plus bound params.
fn in_clause(id: String, ids: Vec<String>) -> (String, Vec<String>) {
    let placeholders = vec!["?"; ids.len()].join(", ");
    let mut params = Vec::with_capacity(ids.len() + 1);
    params.push(id);
    params.extend(ids);
    (placeholders, params)
}

/// The adoption transaction (phase-3 W15). Runs inside `BEGIN IMMEDIATE`:
/// re-derives the relation against the live lineage, quarantines the local
/// fork, imports the remote fork and moves the head to the remote tip.
fn adopt_lineage_in(
    tx: &Transaction<'_>,
    store: &SqliteStore,
    export: &LineageExport,
    now: UtcTimestamp,
) -> Result<LineageAdoption, ContinuityError> {
    let individual_id = export.head.individual_id;
    let individual = individual_id.to_string();

    let Some(previous_head) = read_head_row(tx, individual_id)? else {
        return Err(ContinuityError::IndividualNotFound(individual_id));
    };

    // The relation is re-derived from the live chain, not taken from the
    // caller's snapshot: whatever moved between the export and this
    // transaction, the store decides against its own durable state.

    // Re-derive the relation from the live chain. Generation equals index on
    // a validated chain, so the fork base is `local[base_generation]`.
    let local = commits_in(tx, individual_id)?;
    let relation = compare_lineage(&local, &export.commits);
    let relation_kind = match &relation {
        LineageRelation::RemoteAhead { .. } => "remote_ahead".to_owned(),
        LineageRelation::Split(_) => "split".to_owned(),
        other => other.to_string(),
    };
    let (base_generation, local_fork, remote_fork) = match relation {
        LineageRelation::RemoteAhead { missing } => (
            local
                .last()
                .map(|tip| tip.generation)
                .ok_or_else(|| corrupt("no commits to adopt onto"))?,
            Vec::new(),
            missing,
        ),
        LineageRelation::Split(split) => {
            (split.base_generation, split.local_fork, split.remote_fork)
        }
        other => {
            return Err(LineageError::NotAdoptable {
                relation: other.to_string(),
            }
            .into());
        }
    };
    let base_commit_id = local
        .get(base_generation.0 as usize)
        .map(|commit| commit.commit_id)
        .ok_or_else(|| corrupt("fork base commit is missing from the local chain"))?;

    // Fail-closed collision checks before anything is written.
    for commit in &remote_fork {
        let clash = tx
            .query_row(
                "SELECT 1 FROM canonical_commits WHERE commit_id = ?1",
                params![commit.commit_id.to_string()],
                |_| Ok(()),
            )
            .optional()
            .map_err(map_sqlite)?;
        if clash.is_some() {
            return Err(LineageError::DuplicateCommit {
                commit: commit.commit_id.to_string(),
            }
            .into());
        }
        if let Some(proposal_id) = commit.proposal_id {
            let clash = tx
                .query_row(
                    "SELECT 1 FROM mutation_proposals WHERE proposal_id = ?1",
                    params![proposal_id.to_string()],
                    |_| Ok(()),
                )
                .optional()
                .map_err(map_sqlite)?;
            if clash.is_some() {
                return Err(LineageError::DuplicateProposal {
                    proposal: proposal_id.to_string(),
                }
                .into());
            }
        }
    }
    let common = export.commits.len() - remote_fork.len();
    for index in common..export.commits.len() {
        let proposal = &export.proposals[index - 1];
        let clash = tx
            .query_row(
                "SELECT 1 FROM activation_receipts
                 WHERE individual_id = ?1 AND idempotency_key = ?2",
                params![individual, proposal.idempotency_key],
                |_| Ok(()),
            )
            .optional()
            .map_err(map_sqlite)?;
        if clash.is_some() {
            return Err(LineageError::DuplicateIdempotencyKey {
                key: proposal.idempotency_key.clone(),
            }
            .into());
        }
    }

    // The local fork must not carry retention enforcement: its tombstones
    // would survive as local evidence surgery with no receipt after rejoin.
    let fork_proposal_ids: Vec<String> = local_fork
        .iter()
        .filter_map(|commit| commit.proposal_id.map(|p| p.to_string()))
        .collect();
    if !fork_proposal_ids.is_empty() {
        let (placeholders, params) = in_clause(individual.clone(), fork_proposal_ids.clone());
        let retention: Vec<String> = {
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT proposal_id FROM mutation_proposals
                     WHERE individual_id = ? AND operation = 'expire' AND proposal_id IN ({placeholders})"
                ))
                .map_err(map_sqlite)?;
            stmt.query_map(params_from_iter(params), |r| r.get(0))
                .map_err(map_sqlite)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite)?
        };
        if let Some(proposal) = retention.first() {
            return Err(LineageError::ForkHoldsRetention {
                proposal: proposal.clone(),
            }
            .into());
        }
    }

    // ---- Quarantine the local fork --------------------------------------
    let fork_commit_ids: Vec<String> = local_fork
        .iter()
        .map(|commit| commit.commit_id.to_string())
        .collect();
    let (quarantined_state_record_ids, restored_state_record_ids) =
        quarantine_fork_in(tx, &individual, base_commit_id, &fork_commit_ids)?;

    // ---- Drop the local fork --------------------------------------------
    delete_fork_in(tx, &individual, &fork_commit_ids, &fork_proposal_ids)?;

    // ---- Import the remote fork -----------------------------------------
    let common = export.commits.len() - remote_fork.len();
    import_fork_in(tx, export, common, &remote_fork, now)?;

    // ---- Move the head and fence the old writers -------------------------
    // The adopted epoch never decreases. Strictly greater than the local
    // current means the remote writer won the epoch race; equal bumps by one
    // so the rejoining writer's cached identity is fenced and it must claim
    // afresh (writer_epochs rows 1..=current exist, so neither value can
    // collide with the claim primary key).
    let tip = remote_fork
        .last()
        .ok_or_else(|| corrupt("an adoptable relation always carries remote commits"))?;
    let remote_epoch = export.head.writer_epoch;
    let adopted_writer_epoch = if remote_epoch > previous_head.writer_epoch {
        remote_epoch
    } else if remote_epoch == previous_head.writer_epoch {
        previous_head.writer_epoch.next()
    } else {
        previous_head.writer_epoch
    };
    let changed = tx
        .execute(
            "UPDATE individuals SET current_writer_epoch = ?2
             WHERE individual_id = ?1 AND current_writer_epoch = ?3",
            params![
                individual,
                to_i64(adopted_writer_epoch.0, "writer_epoch")?,
                to_i64(previous_head.writer_epoch.0, "writer_epoch")?
            ],
        )
        .map_err(map_sqlite)?;
    if changed != 1 {
        return Err(corrupt(
            "writer epoch changed inside the rejoin transaction",
        ));
    }
    tx.execute(
        "INSERT INTO continuity_heads(individual_id, commit_id, generation, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            individual,
            tip.commit_id.to_string(),
            to_i64(tip.generation.0, "generation")?,
            now.unix_millis()
        ],
    )
    .map_err(map_sqlite)?;

    let adoption = LineageAdoption {
        previous_head: ContinuityHead {
            individual_id,
            commit_id: previous_head.commit_id,
            generation: previous_head.generation,
            writer_epoch: previous_head.writer_epoch,
            updated_at: previous_head.updated_at,
        },
        adopted_head: ContinuityHead {
            individual_id,
            commit_id: tip.commit_id,
            generation: tip.generation,
            writer_epoch: adopted_writer_epoch,
            updated_at: now,
        },
        adopted_writer_epoch,
        quarantined_state_record_ids: quarantined_state_record_ids.clone(),
        restored_state_record_ids: restored_state_record_ids.clone(),
        adopted_commits: remote_fork.len(),
    };
    insert_audit(
        tx,
        store,
        individual_id,
        AuditKind::LineageAdopted,
        (Some(tip.commit_id), None),
        serde_json::json!({
            "relation": relation_kind,
            "fork_base_commit_id": base_commit_id,
            "quarantined_fork_commits": local_fork.len(),
            "adopted_commits": remote_fork.len(),
            "remote_writer_epoch": remote_epoch,
            "previous_writer_epoch": previous_head.writer_epoch,
            "adopted_writer_epoch": adopted_writer_epoch,
            "quarantined_state_record_ids": &adoption.quarantined_state_record_ids,
            "restored_state_record_ids": &adoption.restored_state_record_ids,
            "limits": "records invalidated through the belief closure by fork corrections \
                       keep their invalidated lifecycle; the fork commit that caused it is \
                       quarantined and re-attributed to the fork base",
        }),
        now,
    )?;
    Ok(adoption)
}

/// The quarantine phase of adoption. Returns the ids this phase transitioned.
///
/// Records the fork created leave the current view (`superseded`); records a
/// fork record had superseded come back (`active`); records a fork correction
/// invalidated through the belief closure have no causal back-pointer and are
/// conservatively left in place — the adoption audit names that limit.
fn quarantine_fork_in(
    tx: &Transaction<'_>,
    individual: &str,
    base_commit_id: CommitId,
    fork_commit_ids: &[String],
) -> Result<(Vec<MemoryId>, Vec<MemoryId>), ContinuityError> {
    let mut quarantined = Vec::new();
    let mut restored = Vec::new();
    if fork_commit_ids.is_empty() {
        return Ok((quarantined, restored));
    }
    let (commit_placeholders, commit_params) =
        in_clause(individual.to_owned(), fork_commit_ids.to_vec());

    let fork_records: Vec<String> = {
        let mut stmt = tx
            .prepare(&format!(
                "SELECT state_record_id FROM state_records
                 WHERE individual_id = ? AND created_commit_id IN ({commit_placeholders})"
            ))
            .map_err(map_sqlite)?;
        stmt.query_map(params_from_iter(commit_params.clone()), |r| r.get(0))
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?
    };
    if fork_records.is_empty() {
        // Nothing was derived in the fork; the commits can simply go.
        return Ok((quarantined, restored));
    }
    let (record_placeholders, record_params) =
        in_clause(individual.to_owned(), fork_records.clone());

    // 1) Undo the fork's supersessions: a pre-fork record whose replacement
    // came from the fork becomes active again. A fork record superseded by
    // another fork record is excluded — it stays quarantined.
    let superseded_by_fork: Vec<String> = {
        // `in_clause` params lead with the individual; the query's leading
        // `individual_id = ?` binds to that first element.
        let mut params = Vec::with_capacity(record_params.len() + commit_params.len());
        params.extend(record_params.iter().cloned());
        params.extend(commit_params.iter().skip(1).cloned());
        let mut stmt = tx
            .prepare(&format!(
                "SELECT state_record_id FROM state_records
                 WHERE individual_id = ? AND lifecycle_state = 'superseded'
                 AND superseded_by_state_record_id IN ({record_placeholders})
                 AND created_commit_id NOT IN ({commit_placeholders})"
            ))
            .map_err(map_sqlite)?;
        stmt.query_map(params_from_iter(params), |r| r.get(0))
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?
    };
    for record_id in &superseded_by_fork {
        let changed = tx
            .execute(
                "UPDATE state_records
                 SET lifecycle_state = 'active', superseded_by_state_record_id = NULL
                 WHERE state_record_id = ?1 AND lifecycle_state = 'superseded'",
                params![record_id],
            )
            .map_err(map_sqlite)?;
        if changed != 1 {
            return Err(corrupt(format!(
                "record {record_id} changed inside the rejoin transaction"
            )));
        }
        restored.push(parse("state_records.state_record_id", record_id)?);
    }

    // 2) Records the fork itself created and left active are quarantined:
    // they stay on disk with their provenance, but out of the current view.
    let fork_actives: Vec<String> = {
        let mut stmt = tx
            .prepare(&format!(
                "SELECT state_record_id FROM state_records
                 WHERE individual_id = ? AND lifecycle_state = 'active'
                 AND created_commit_id IN ({commit_placeholders})"
            ))
            .map_err(map_sqlite)?;
        stmt.query_map(params_from_iter(commit_params.clone()), |r| r.get(0))
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?
    };
    for record_id in &fork_actives {
        // The invariant trigger requires a `superseded` row to carry a
        // back-pointer, but a quarantined record was not replaced by any
        // single record — the adoption replaced its whole fork. The record
        // therefore points at itself, and the `LineageAdopted` audit event
        // names the real cause; the restore query below only resurrects
        // pre-fork records, so a self-pointer can never be resurrected.
        let changed = tx
            .execute(
                "UPDATE state_records
                 SET lifecycle_state = 'superseded',
                     superseded_by_state_record_id = state_record_id
                 WHERE state_record_id = ?1 AND lifecycle_state = 'active'",
                params![record_id],
            )
            .map_err(map_sqlite)?;
        if changed != 1 {
            return Err(corrupt(format!(
                "fork record {record_id} changed inside the rejoin transaction"
            )));
        }
        quarantined.push(parse("state_records.state_record_id", record_id)?);
    }

    // 3) The fork commits are about to be deleted; every record they created
    // is re-attributed to the fork base so the deferred foreign key keeps
    // holding. The audit names the re-attribution.
    let mut params = Vec::with_capacity(commit_params.len() + 1);
    params.push(base_commit_id.to_string());
    params.push(individual.to_owned());
    params.extend(commit_params.iter().skip(1).cloned());
    tx.execute(
        &format!(
            "UPDATE state_records SET created_commit_id = ?1
             WHERE individual_id = ?2 AND created_commit_id IN ({commit_placeholders})"
        ),
        params_from_iter(params),
    )
    .map_err(map_sqlite)?;
    Ok((quarantined, restored))
}

/// Drop the local fork's rows. Order matters: the head row first (it names a
/// fork commit), then the proposal-dependent rows, then the commits (their
/// `proposal_id` foreign key into `mutation_proposals` is immediate, so
/// proposals go last), then the proposals. Audit rows naming fork commits
/// carry no foreign key and stay as history.
fn delete_fork_in(
    tx: &Transaction<'_>,
    individual: &str,
    fork_commit_ids: &[String],
    fork_proposal_ids: &[String],
) -> Result<(), ContinuityError> {
    tx.execute(
        "DELETE FROM continuity_heads WHERE individual_id = ?1",
        params![individual],
    )
    .map_err(map_sqlite)?;
    if !fork_proposal_ids.is_empty() {
        let (placeholders, params) = in_clause(individual.to_owned(), fork_proposal_ids.to_vec());
        tx.execute(
            &format!(
                "DELETE FROM activation_receipts
                 WHERE individual_id = ? AND proposal_id IN ({placeholders})"
            ),
            params_from_iter(params.clone()),
        )
        .map_err(map_sqlite)?;
        tx.execute(
            &format!("DELETE FROM mutation_decisions WHERE proposal_id IN ({placeholders})"),
            params_from_iter(params.iter().skip(1).cloned()),
        )
        .map_err(map_sqlite)?;
    }
    if !fork_commit_ids.is_empty() {
        let (placeholders, params) = in_clause(individual.to_owned(), fork_commit_ids.to_vec());
        tx.execute(
            &format!(
                "DELETE FROM canonical_commits
                 WHERE individual_id = ? AND commit_id IN ({placeholders})"
            ),
            params_from_iter(params),
        )
        .map_err(map_sqlite)?;
    }
    if !fork_proposal_ids.is_empty() {
        let (placeholders, params) = in_clause(individual.to_owned(), fork_proposal_ids.to_vec());
        tx.execute(
            &format!(
                "DELETE FROM mutation_proposals
                 WHERE individual_id = ? AND proposal_id IN ({placeholders})"
            ),
            params_from_iter(params),
        )
        .map_err(map_sqlite)?;
    }
    Ok(())
}

/// Import the remote fork (payload-free): proposals and decisions first,
/// then the commits root-first (each predecessor arrives before its child),
/// then the receipts, whose immediate commit foreign keys are satisfied.
fn import_fork_in(
    tx: &Transaction<'_>,
    export: &LineageExport,
    common: usize,
    remote_fork: &[CanonicalCommit],
    now: UtcTimestamp,
) -> Result<(), ContinuityError> {
    for offset in 0..remote_fork.len() {
        let index = common + offset - 1;
        insert_proposal(tx, &export.proposals[index], now)?;
        insert_decision(tx, &export.decisions[index])?;
    }
    for commit in remote_fork {
        tx.execute(
            "INSERT INTO canonical_commits(
                commit_id, individual_id, generation, predecessor_commit_id,
                proposal_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                commit.commit_id.to_string(),
                commit.individual_id.to_string(),
                to_i64(commit.generation.0, "generation")?,
                commit.predecessor_commit_id.map(|p| p.to_string()),
                commit.proposal_id.map(|p| p.to_string()),
                commit.created_at.unix_millis(),
            ],
        )
        .map_err(map_sqlite)?;
    }
    for (offset, commit) in remote_fork.iter().enumerate() {
        let index = common + offset - 1;
        let receipt = &export.receipts[index];
        let proposal = &export.proposals[index];
        debug_assert_eq!(receipt.commit_id, commit.commit_id);
        debug_assert_eq!(receipt.proposal_id, proposal.proposal_id);
        tx.execute(
            &format!(
                "INSERT INTO activation_receipts({RECEIPT_COLUMNS}, idempotency_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            params![
                receipt.receipt_id.to_string(),
                receipt.individual_id.to_string(),
                receipt.proposal_id.to_string(),
                receipt.commit_id.to_string(),
                receipt.predecessor_commit_id.to_string(),
                to_i64(receipt.generation.0, "generation")?,
                receipt.created_at.unix_millis(),
                proposal.idempotency_key,
            ],
        )
        .map_err(map_sqlite)?;
    }
    Ok(())
}

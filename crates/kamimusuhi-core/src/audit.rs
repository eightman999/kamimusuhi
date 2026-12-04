//! Durable audit events.
//!
//! Audit events live in the same correctness domain as the canonical
//! transaction: a significant transition and its audit row are committed
//! together or not at all. Operational JSONL tracing is a separate concern.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ids::{AuditEventId, CommitId, IndividualId, ProposalId};
use crate::time::UtcTimestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    IndividualCreated,
    WriterEpochClaimed,
    /// A writer released its epoch without a fight (phase-3 W15 handoff).
    /// Older-epoch writes are fenced from this point on, even though the
    /// numeric epoch has not moved yet.
    WriterEpochReleased,
    /// A stale write (fenced epoch or stale predecessor) was durably kept,
    /// not applied and not silently dropped (phase-3 W15).
    StaleWriteQuarantined,
    /// A partitioned lineage was rejoined by adopting a remote lineage:
    /// the local fork was quarantined and the remote fork imported under
    /// one lineage receipt (phase-3 W15).
    LineageAdopted,
    MutationProposed,
    MutationRejected,
    ContinuityActivated,
    StateSuperseded,
    /// A retention decision was applied: evidence tombstoned, derived views
    /// invalidated, and the closure recorded under one lineage receipt.
    RetentionEnforced,
    BeliefDerived,
    /// An autonomous self-domain change was applied. Every application is
    /// audited, rollback or not (phase-3 W14).
    SelfMutationApplied,
    /// A self change was undone by a rollback correction after a
    /// continuity-regression signal (phase-3 W14).
    SelfMutationRolledBack,
}

impl AuditKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IndividualCreated => "individual.created",
            Self::WriterEpochClaimed => "writer.epoch_claimed",
            Self::WriterEpochReleased => "writer.epoch_released",
            Self::StaleWriteQuarantined => "writer.stale_write_quarantined",
            Self::LineageAdopted => "lineage.adopted",
            Self::MutationProposed => "mutation.proposed",
            Self::MutationRejected => "mutation.rejected",
            Self::ContinuityActivated => "continuity.activated",
            Self::StateSuperseded => "state.superseded",
            Self::RetentionEnforced => "retention.enforced",
            Self::BeliefDerived => "belief.derived",
            Self::SelfMutationApplied => "self.mutation_applied",
            Self::SelfMutationRolledBack => "self.mutation_rolled_back",
        }
    }
}

impl fmt::Display for AuditKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown audit kind {0:?}")]
pub struct UnknownAuditKind(pub String);

impl FromStr for AuditKind {
    type Err = UnknownAuditKind;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "individual.created" => Self::IndividualCreated,
            "writer.epoch_claimed" => Self::WriterEpochClaimed,
            "writer.epoch_released" => Self::WriterEpochReleased,
            "writer.stale_write_quarantined" => Self::StaleWriteQuarantined,
            "lineage.adopted" => Self::LineageAdopted,
            "mutation.proposed" => Self::MutationProposed,
            "mutation.rejected" => Self::MutationRejected,
            "continuity.activated" => Self::ContinuityActivated,
            "state.superseded" => Self::StateSuperseded,
            "retention.enforced" => Self::RetentionEnforced,
            "belief.derived" => Self::BeliefDerived,
            "self.mutation_applied" => Self::SelfMutationApplied,
            "self.mutation_rolled_back" => Self::SelfMutationRolledBack,
            other => return Err(UnknownAuditKind(other.to_owned())),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub audit_event_id: AuditEventId,
    pub individual_id: IndividualId,
    pub kind: AuditKind,
    pub commit_id: Option<CommitId>,
    pub proposal_id: Option<ProposalId>,
    /// Structured detail (IDs, reason codes, versions). Never raw private
    /// payloads or secrets.
    pub payload: serde_json::Value,
    pub created_at: UtcTimestamp,
}

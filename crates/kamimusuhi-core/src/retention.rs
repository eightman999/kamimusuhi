//! Retention semantics: when a [`RetentionClass`] expires and what a deletion
//! decision must contain.
//!
//! Nothing here deletes anything. [`RetentionPolicyV0`] is the deterministic
//! rule set, [`RetentionDecision`] is the typed payload a proposal carries, and
//! the store computes the closure the decision names. The deletion itself is
//! applied only inside an activated canonical commit (audit A04, phase-3 W10).
//!
//! Boundary rule: a record is due when
//! `created_at <= now - max_age` (inclusive). The arithmetic saturates, so a
//! clock before the epoch cannot overflow into "delete everything".
//!
//! Destructive parameters are fail-safe: a zero window is treated as "no
//! window" (retain), not "expire immediately". Operators who want to stop
//! retention for a class disable it explicitly; nobody gets a mass delete from
//! an accidental `0`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::evidence::RetentionClass;
use crate::ids::{
    C0ProposalId, CommitId, EvidenceId, IndividualId, MemoryId, ProposalId, ReceiptId,
};
use crate::time::UtcTimestamp;

pub const DAY_MILLIS: u64 = 24 * 60 * 60 * 1000;

/// Deterministic per-class retention rules.
///
/// A window is the maximum age a live record may reach. `None` means "retain
/// indefinitely". The defaults are deliberately conservative:
///
/// | class      | default window |
/// |------------|----------------|
/// | ephemeral  | 7 days         |
/// | standard   | 365 days       |
/// | sensitive  | 30 days        |
///
/// `MutationPolicyV0` enforces exactly these windows. A store-side planner uses
/// the same value, so a proposal cannot name a longer retention than the
/// policy allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicyV0 {
    pub ephemeral_max_age_millis: Option<u64>,
    pub standard_max_age_millis: Option<u64>,
    pub sensitive_max_age_millis: Option<u64>,
}

impl RetentionPolicyV0 {
    pub const DEFAULT: Self = Self {
        ephemeral_max_age_millis: Some(7 * DAY_MILLIS),
        standard_max_age_millis: Some(365 * DAY_MILLIS),
        sensitive_max_age_millis: Some(30 * DAY_MILLIS),
    };

    /// The effective window for `class`, or `None` when it is retained.
    ///
    /// `Some(0)` is deliberately read as "disabled" so a zero cannot turn a
    /// retention configuration into a delete-everything instruction.
    pub const fn window_millis(self, class: RetentionClass) -> Option<u64> {
        let configured = match class {
            RetentionClass::Ephemeral => self.ephemeral_max_age_millis,
            RetentionClass::Standard => self.standard_max_age_millis,
            RetentionClass::Sensitive => self.sensitive_max_age_millis,
        };
        match configured {
            Some(0) | None => None,
            Some(window) => Some(window),
        }
    }

    /// The newest `created_at` that is still due at `now`, or `None` when the
    /// class is retained.
    pub fn cutoff(self, class: RetentionClass, now: UtcTimestamp) -> Option<UtcTimestamp> {
        let window = self.window_millis(class)?;
        let window = i64::try_from(window).unwrap_or(i64::MAX);
        Some(UtcTimestamp::from_unix_millis(
            now.unix_millis().saturating_sub(window),
        ))
    }

    /// Whether a record of `class` created at `created_at` is due at `now`.
    /// Inclusive at the boundary: exactly one window old is due.
    pub fn is_due(
        self,
        class: RetentionClass,
        created_at: UtcTimestamp,
        now: UtcTimestamp,
    ) -> bool {
        self.cutoff(class, now)
            .is_some_and(|cutoff| created_at.unix_millis() <= cutoff.unix_millis())
    }
}

impl Default for RetentionPolicyV0 {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Why a retention decision exists. V0 only automates TTL expiry; an explicit
/// operator deletion would need its own reason and authority, not this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionReason {
    TtlExpired,
}

impl RetentionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TtlExpired => "ttl_expired",
        }
    }
}

/// The typed payload of an `episodic.expire` proposal.
///
/// `targets` are the records that were due by their own class and age.
/// `closure` is `targets` plus every evidence record derived from or duplicated
/// from them: deleting a source must not leave a summary of it behind. The
/// proposal's `evidence_refs` is exactly `closure`, so the policy can check the
/// closure against the resolved evidence without trusting the payload alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionDecision {
    pub retention_class: RetentionClass,
    pub reason: RetentionReason,
    /// Only records created at or before this instant may be targets.
    pub cutoff: UtcTimestamp,
    pub targets: Vec<EvidenceId>,
    pub closure: Vec<EvidenceId>,
}

impl RetentionDecision {
    pub fn closure_set(&self) -> BTreeSet<EvidenceId> {
        self.closure.iter().copied().collect()
    }

    pub fn target_set(&self) -> BTreeSet<EvidenceId> {
        self.targets.iter().copied().collect()
    }

    /// Structural invariants that do not need store access.
    pub fn is_well_formed(&self) -> bool {
        if self.targets.is_empty() || self.closure.is_empty() {
            return false;
        }
        if self.targets.iter().any(|id| id.is_nil()) || self.closure.iter().any(|id| id.is_nil()) {
            return false;
        }
        if self.target_set().len() != self.targets.len()
            || self.closure_set().len() != self.closure.len()
        {
            return false;
        }
        self.target_set().is_subset(&self.closure_set())
    }
}

/// What one retention plan would delete and invalidate. Produced by the store;
/// the canonical decision is `self.decision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionPlan {
    pub decision: RetentionDecision,
    /// Every state record citing the closure (any lifecycle state).
    pub state_records_at_risk: Vec<MemoryId>,
    /// Pending C0 proposals whose reflection or cited evidence is in the
    /// closure. They are quarantined, never silently accepted.
    pub c0_proposals_at_risk: Vec<C0ProposalId>,
    /// Lineage receipts that created the state records above.
    pub lineage_receipts_at_risk: Vec<ReceiptId>,
}

impl RetentionPlan {
    pub fn is_empty(&self) -> bool {
        self.decision.targets.is_empty()
    }
}

/// One durable row of the deletion ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceDeletion {
    pub evidence_id: EvidenceId,
    pub individual_id: IndividualId,
    pub retention_class: RetentionClass,
    pub reason: RetentionReason,
    /// True when the record was due by its own age; false when it was pulled in
    /// because it is derived from a due record.
    pub is_target: bool,
    /// The due target(s) this record derives from. Empty for a target itself.
    pub origin_targets: Vec<EvidenceId>,
    pub proposal_id: ProposalId,
    pub commit_id: CommitId,
    pub receipt_id: ReceiptId,
    pub deleted_at: UtcTimestamp,
}

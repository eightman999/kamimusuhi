//! Guarded canonical mutations: proposals, decisions and the deterministic
//! `MutationPolicyV0`.
//!
//! Nothing in this module writes state. A Persona Core or worker only ever
//! produces a proposal; the Continuity Kernel decides whether it is activated.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::belief::DerivationProvenance;
use crate::continuity::{ContinuityHead, ExpectedHead, WriterIdentity};
use crate::domain_separation::{
    SeparationContext, check_belief_derivation, check_domain_separation,
};
use crate::evidence::EvidenceSnapshot;
use crate::ids::{EvidenceId, IndividualId, MemoryId, PolicyVersion, ProposalId};
use crate::memory::StateRecordFacts;
use crate::persona::ProposalDraft;
use crate::retention::{RetentionDecision, RetentionPolicyV0, RetentionReason};
use crate::self_model::PolicyHistory;
use crate::time::UtcTimestamp;

/// Durable state domain a proposal targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationDomain {
    /// What happened: captured interaction episodes.
    Episodic,
    /// Facts about other people/agents, e.g. the user's stated preferences.
    Relationship,
    /// Kamimusuhi's own self-model. Reserved in phase 1; no operation accepts it yet.
    #[serde(rename = "self")]
    SelfModel,
}

impl MutationDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Relationship => "relationship",
            Self::SelfModel => "self",
        }
    }
}

impl fmt::Display for MutationDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MutationDomain {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "episodic" => Self::Episodic,
            "relationship" => Self::Relationship,
            "self" => Self::SelfModel,
            other => return Err(UnknownVocabulary::new("domain", other)),
        })
    }
}

/// Operation applied inside a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOperation {
    /// Record an episode as it was observed.
    Capture,
    /// Assert a fact about a subject.
    Fact,
    /// Explicitly supersede a prior fact.
    Correction,
    /// Enforce a retention decision: tombstone evidence that has expired and
    /// invalidate everything derived from it (phase-3 W10). Accepted only in
    /// the episodic domain, and only through the commit path.
    Expire,
    /// Derive a belief from upstream state records (claims or beliefs).
    /// State-derived, unlike `Fact`/`Capture` which are evidence-derived.
    Derive,
}

impl MutationOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Fact => "fact",
            Self::Correction => "correction",
            Self::Expire => "expire",
            Self::Derive => "derive",
        }
    }
}

impl fmt::Display for MutationOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MutationOperation {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "capture" => Self::Capture,
            "fact" => Self::Fact,
            "correction" => Self::Correction,
            "expire" => Self::Expire,
            "derive" => Self::Derive,
            other => return Err(UnknownVocabulary::new("operation", other)),
        })
    }
}

/// How the underlying content came to exist. `Dream`/`Simulated` content must
/// never be stored as an external event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginClass {
    Observed,
    Reported,
    Inferred,
    Simulated,
    Dream,
    Replayed,
}

impl OriginClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Reported => "reported",
            Self::Inferred => "inferred",
            Self::Simulated => "simulated",
            Self::Dream => "dream",
            Self::Replayed => "replayed",
        }
    }

    /// Origins that may stand in for something that happened in the world.
    pub const fn is_external_event(self) -> bool {
        matches!(self, Self::Observed | Self::Reported)
    }
}

impl fmt::Display for OriginClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OriginClass {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "observed" => Self::Observed,
            "reported" => Self::Reported,
            "inferred" => Self::Inferred,
            "simulated" => Self::Simulated,
            "dream" => Self::Dream,
            "replayed" => Self::Replayed,
            other => return Err(UnknownVocabulary::new("origin_class", other)),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {field} value {value:?}")]
pub struct UnknownVocabulary {
    pub field: &'static str,
    pub value: String,
}

impl UnknownVocabulary {
    pub fn new(field: &'static str, value: &str) -> Self {
        Self {
            field,
            value: value.to_owned(),
        }
    }
}

/// A fully attributed request to change canonical state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationProposal {
    pub proposal_id: ProposalId,
    pub individual_id: IndividualId,
    pub domain: MutationDomain,
    pub operation: MutationOperation,
    pub subject_key: Option<String>,
    pub candidate: serde_json::Value,
    pub expected_head: ExpectedHead,
    pub evidence_refs: Vec<EvidenceId>,
    /// The state record this proposal replaces. Only a
    /// [`MutationOperation::Correction`] may set it, and the old record is
    /// marked superseded rather than rewritten.
    pub supersedes: Option<MemoryId>,
    pub origin_class: OriginClass,
    /// Derivation provenance when this proposal derives a belief from
    /// upstream state records ([`MutationOperation::Derive`]). `None` for
    /// captures, facts and corrections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derivation: Option<DerivationProvenance>,
    pub requested_by: WriterIdentity,
    pub policy_version: PolicyVersion,
    pub idempotency_key: String,
    pub created_at: UtcTimestamp,
}

/// The runtime-owned part of a proposal: everything a Persona Core draft is
/// not allowed to decide for itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalAttribution {
    pub proposal_id: ProposalId,
    pub individual_id: IndividualId,
    pub expected_head: ExpectedHead,
    pub requested_by: WriterIdentity,
    pub policy_version: PolicyVersion,
    pub idempotency_key: String,
    pub created_at: UtcTimestamp,
}

impl MutationProposal {
    /// Attach head, writer authority and policy version to a Persona Core draft.
    pub fn from_draft(draft: ProposalDraft, attribution: ProposalAttribution) -> Self {
        Self {
            proposal_id: attribution.proposal_id,
            individual_id: attribution.individual_id,
            domain: draft.domain,
            operation: draft.operation,
            subject_key: draft.subject_key,
            candidate: draft.candidate,
            expected_head: attribution.expected_head,
            evidence_refs: draft.evidence_refs,
            supersedes: draft.supersedes,
            origin_class: draft.origin_class,
            derivation: None,
            requested_by: attribution.requested_by,
            policy_version: attribution.policy_version,
            idempotency_key: attribution.idempotency_key,
            created_at: attribution.created_at,
        }
    }

    /// Build the typed `episodic.expire` proposal for a retention decision.
    ///
    /// The candidate carries only IDs, the class, the cutoff and the count-free
    /// reason — never record content. `evidence_refs` is the deletion closure,
    /// so the policy can verify it against resolved lineage.
    pub fn for_retention(
        decision: &RetentionDecision,
        attribution: ProposalAttribution,
    ) -> Result<Self, String> {
        let candidate = serde_json::to_value(decision)
            .map_err(|e| format!("serialize retention decision: {e}"))?;
        Ok(Self {
            proposal_id: attribution.proposal_id,
            individual_id: attribution.individual_id,
            domain: MutationDomain::Episodic,
            operation: MutationOperation::Expire,
            subject_key: None,
            candidate,
            expected_head: attribution.expected_head,
            evidence_refs: decision.closure.clone(),
            supersedes: None,
            derivation: None,
            origin_class: OriginClass::Observed,
            requested_by: attribution.requested_by,
            policy_version: attribution.policy_version,
            idempotency_key: attribution.idempotency_key,
            created_at: attribution.created_at,
        })
    }

    /// Checks that do not need any store access. Failing these means the
    /// proposal cannot even be recorded, so they are errors, not decisions.
    pub fn validate_structure(&self) -> Result<(), String> {
        if self.proposal_id.is_nil() {
            return Err("proposal_id is nil".to_owned());
        }
        if self.individual_id.is_nil() {
            return Err("individual_id is nil".to_owned());
        }
        if self.expected_head.commit_id.is_nil() {
            return Err("expected_head.commit_id is nil".to_owned());
        }
        if self.idempotency_key.trim().is_empty() {
            return Err("idempotency_key is empty".to_owned());
        }
        if self.requested_by.node_id.is_nil() || self.requested_by.boot_id.is_nil() {
            return Err("requested_by has a nil node_id or boot_id".to_owned());
        }
        if self.operation == MutationOperation::Derive && self.derivation.is_none() {
            return Err("derive operation requires derivation provenance".to_owned());
        }
        if self.operation != MutationOperation::Derive && self.derivation.is_some() {
            return Err("derivation provenance requires the derive operation".to_owned());
        }
        if self.operation == MutationOperation::Derive {
            // A belief is state-derived: citing evidence would blur the
            // claim/belief lineage distinction the graph is built on.
            if !self.evidence_refs.is_empty() {
                return Err("derive operation must not cite evidence".to_owned());
            }
            // A belief must never present itself as something that happened
            // in the world (fail-closed: no silent reclassification of
            // internal state as an external event).
            if self.origin_class.is_external_event() {
                return Err("derive operation requires a non-external origin_class".to_owned());
            }
        }
        if let Some(derivation) = &self.derivation
            && let Err(reason) = derivation.validate()
        {
            return Err(reason.to_string());
        }
        Ok(())
    }

    /// Canonical text of the content that must be identical for two proposals
    /// sharing an idempotency key. Anything else (IDs, timestamps, writer)
    /// may legitimately differ between retries.
    pub fn payload_fingerprint(&self) -> String {
        let mut evidence: Vec<String> =
            self.evidence_refs.iter().map(ToString::to_string).collect();
        evidence.sort_unstable();
        let fingerprint = serde_json::json!({
            "domain": self.domain,
            "operation": self.operation,
            "subject_key": self.subject_key,
            "candidate": self.candidate,
            "evidence_refs": evidence,
            "supersedes": self.supersedes,
            "origin_class": self.origin_class,
            "derivation": self.derivation,
            "expected_head": self.expected_head,
        });
        // serde_json sorts object keys (BTreeMap) so this is deterministic.
        fingerprint.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Accept,
    Reject,
    Quarantine,
}

impl Disposition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Quarantine => "quarantine",
        }
    }
}

impl fmt::Display for Disposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Disposition {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "accept" => Self::Accept,
            "reject" => Self::Reject,
            "quarantine" => Self::Quarantine,
            other => return Err(UnknownVocabulary::new("disposition", other)),
        })
    }
}

/// Why a proposal was accepted or refused. Stable codes for audit and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReasonCode {
    Accepted,
    /// `expected_head` no longer matches the current head.
    StalePredecessor,
    /// The proposing writer's epoch has been superseded by a newer claimant.
    StaleWriterEpoch,
    MissingEvidence,
    /// A cited evidence record does not exist in this store.
    EvidenceNotFound,
    /// A cited evidence record belongs to a different individual.
    EvidenceOwnerMismatch,
    /// The cited evidence cannot support the targeted domain (Library text or
    /// resource output offered as first-party testimony, a derived summary
    /// offered as a raw capture, ...).
    EvidenceDomainMismatch,
    /// Outside content was offered as a statement about Kamimusuhi itself.
    SelfDomainContamination,
    /// A correction named no target, or a target that cannot be superseded.
    SupersedeTargetInvalid,
    /// The cited evidence, or something it rests on, has been corrected. It
    /// cannot support a new current fact until fresh evidence re-establishes
    /// one.
    EvidenceCorrected,
    UnsupportedOperation,
    PolicyVersionMismatch,
    IndividualMismatch,
    DuplicateProposalPayloadMismatch,
    /// Dream/simulated/inferred/replayed content offered as an external fact.
    OriginNotExternal,
    /// A cited record was deleted by retention enforcement and cannot support
    /// or be targeted by a new canonical fact.
    EvidenceDeleted,
    /// A retention proposal named a record that is not due under the policy,
    /// or a cutoff later than the policy permits.
    RetentionNotDue,
    /// A retention target's stored class differs from the decision's class.
    RetentionClassMismatch,
    /// The decision's closure does not match the closure computed from the
    /// store's current lineage.
    RetentionClosureMismatch,
    /// A retention target is missing, already deleted, or owned by another
    /// individual.
    RetentionTargetInvalid,
    /// A belief derivation would create a dependency cycle.
    BeliefCycle,
    /// A belief cites an upstream state record that is missing or not current.
    BeliefOrphan,
    /// A belief cites upstream state in a different domain (or subject) than
    /// the belief itself.
    BeliefDomainMismatch,
    /// Dream-labelled content was offered to the baseline policy. Dream output
    /// is permanently internally generated and may only travel through the
    /// dream/self policy lane (phase-3 W14).
    DreamRequiresPolicyV1,
    /// A self-domain change arrived while the policy window's application
    /// budget was exhausted.
    SelfRateLimited,
    /// A self-domain change (or the window's cumulative change) exceeded the
    /// bounded change magnitude.
    SelfMagnitudeExceeded,
    /// A self-domain change violated a structural invariant: not internally
    /// generated, missing or dishonest magnitude, protected field rewritten,
    /// no content change, ...
    SelfInvariantViolation,
    /// The store could not supply the self-domain ledger the policy needs to
    /// decide. Absent history is not treated as an empty history.
    SelfLedgerUnavailable,
    MalformedProposal,
}

impl ReasonCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "ACCEPTED",
            Self::StalePredecessor => "STALE_PREDECESSOR",
            Self::StaleWriterEpoch => "STALE_WRITER_EPOCH",
            Self::MissingEvidence => "MISSING_EVIDENCE",
            Self::EvidenceNotFound => "EVIDENCE_NOT_FOUND",
            Self::EvidenceOwnerMismatch => "EVIDENCE_OWNER_MISMATCH",
            Self::EvidenceDomainMismatch => "EVIDENCE_DOMAIN_MISMATCH",
            Self::SelfDomainContamination => "SELF_DOMAIN_CONTAMINATION",
            Self::SupersedeTargetInvalid => "SUPERSEDE_TARGET_INVALID",
            Self::EvidenceCorrected => "EVIDENCE_CORRECTED",
            Self::UnsupportedOperation => "UNSUPPORTED_OPERATION",
            Self::PolicyVersionMismatch => "POLICY_VERSION_MISMATCH",
            Self::IndividualMismatch => "INDIVIDUAL_MISMATCH",
            Self::DuplicateProposalPayloadMismatch => "DUPLICATE_PROPOSAL_PAYLOAD_MISMATCH",
            Self::OriginNotExternal => "ORIGIN_NOT_EXTERNAL",
            Self::EvidenceDeleted => "EVIDENCE_DELETED",
            Self::RetentionNotDue => "RETENTION_NOT_DUE",
            Self::RetentionClassMismatch => "RETENTION_CLASS_MISMATCH",
            Self::RetentionClosureMismatch => "RETENTION_CLOSURE_MISMATCH",
            Self::RetentionTargetInvalid => "RETENTION_TARGET_INVALID",
            Self::BeliefCycle => "BELIEF_CYCLE",
            Self::BeliefOrphan => "BELIEF_ORPHAN",
            Self::BeliefDomainMismatch => "BELIEF_DOMAIN_MISMATCH",
            Self::DreamRequiresPolicyV1 => "DREAM_REQUIRES_POLICY_V1",
            Self::SelfRateLimited => "SELF_RATE_LIMITED",
            Self::SelfMagnitudeExceeded => "SELF_MAGNITUDE_EXCEEDED",
            Self::SelfInvariantViolation => "SELF_INVARIANT_VIOLATION",
            Self::SelfLedgerUnavailable => "SELF_LEDGER_UNAVAILABLE",
            Self::MalformedProposal => "MALFORMED_PROPOSAL",
        }
    }
}

impl fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReasonCode {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "ACCEPTED" => Self::Accepted,
            "STALE_PREDECESSOR" => Self::StalePredecessor,
            "STALE_WRITER_EPOCH" => Self::StaleWriterEpoch,
            "MISSING_EVIDENCE" => Self::MissingEvidence,
            "EVIDENCE_NOT_FOUND" => Self::EvidenceNotFound,
            "EVIDENCE_OWNER_MISMATCH" => Self::EvidenceOwnerMismatch,
            "EVIDENCE_DOMAIN_MISMATCH" => Self::EvidenceDomainMismatch,
            "SELF_DOMAIN_CONTAMINATION" => Self::SelfDomainContamination,
            "SUPERSEDE_TARGET_INVALID" => Self::SupersedeTargetInvalid,
            "EVIDENCE_CORRECTED" => Self::EvidenceCorrected,
            "UNSUPPORTED_OPERATION" => Self::UnsupportedOperation,
            "POLICY_VERSION_MISMATCH" => Self::PolicyVersionMismatch,
            "INDIVIDUAL_MISMATCH" => Self::IndividualMismatch,
            "DUPLICATE_PROPOSAL_PAYLOAD_MISMATCH" => Self::DuplicateProposalPayloadMismatch,
            "ORIGIN_NOT_EXTERNAL" => Self::OriginNotExternal,
            "EVIDENCE_DELETED" => Self::EvidenceDeleted,
            "RETENTION_NOT_DUE" => Self::RetentionNotDue,
            "RETENTION_CLASS_MISMATCH" => Self::RetentionClassMismatch,
            "RETENTION_CLOSURE_MISMATCH" => Self::RetentionClosureMismatch,
            "RETENTION_TARGET_INVALID" => Self::RetentionTargetInvalid,
            "BELIEF_CYCLE" => Self::BeliefCycle,
            "BELIEF_ORPHAN" => Self::BeliefOrphan,
            "BELIEF_DOMAIN_MISMATCH" => Self::BeliefDomainMismatch,
            "DREAM_REQUIRES_POLICY_V1" => Self::DreamRequiresPolicyV1,
            "SELF_RATE_LIMITED" => Self::SelfRateLimited,
            "SELF_MAGNITUDE_EXCEEDED" => Self::SelfMagnitudeExceeded,
            "SELF_INVARIANT_VIOLATION" => Self::SelfInvariantViolation,
            "SELF_LEDGER_UNAVAILABLE" => Self::SelfLedgerUnavailable,
            "MALFORMED_PROPOSAL" => Self::MalformedProposal,
            other => return Err(UnknownVocabulary::new("reason_code", other)),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationDecision {
    pub proposal_id: ProposalId,
    pub disposition: Disposition,
    pub reason_code: ReasonCode,
    /// Human-readable detail for operators. Never raw private content.
    pub detail: Option<String>,
    pub policy_version: PolicyVersion,
    pub decided_at: UtcTimestamp,
}

impl MutationDecision {
    pub fn accept(
        proposal: &MutationProposal,
        policy_version: PolicyVersion,
        decided_at: UtcTimestamp,
    ) -> Self {
        Self {
            proposal_id: proposal.proposal_id,
            disposition: Disposition::Accept,
            reason_code: ReasonCode::Accepted,
            detail: None,
            policy_version,
            decided_at,
        }
    }

    pub fn reject(
        proposal: &MutationProposal,
        reason_code: ReasonCode,
        detail: impl Into<String>,
        policy_version: PolicyVersion,
        decided_at: UtcTimestamp,
    ) -> Self {
        Self {
            proposal_id: proposal.proposal_id,
            disposition: Disposition::Reject,
            reason_code,
            detail: Some(detail.into()),
            policy_version,
            decided_at,
        }
    }

    /// A stale write (fenced epoch or stale predecessor), durably kept for
    /// inspection instead of being silently dropped (phase-3 W15). The
    /// proposal is not applied and not lost: it sits in the quarantine until
    /// an operator or a rejoin decides what to do with it.
    pub fn quarantine(
        proposal: &MutationProposal,
        reason_code: ReasonCode,
        detail: impl Into<String>,
        policy_version: PolicyVersion,
        decided_at: UtcTimestamp,
    ) -> Self {
        Self {
            proposal_id: proposal.proposal_id,
            disposition: Disposition::Quarantine,
            reason_code,
            detail: Some(detail.into()),
            policy_version,
            decided_at,
        }
    }
}

/// What the policy may look at. Loaded before the decision, outside any
/// long-running call, so no canonical transaction is held open while a model
/// or network call runs.
///
/// The evidence and supersession facts are payload-free by construction: a
/// decision must not depend on the text of a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyContext {
    pub current_head: ContinuityHead,
    pub now: UtcTimestamp,
    /// Resolved facts for `proposal.evidence_refs`, lineage included.
    pub evidence: EvidenceSnapshot,
    /// Facts about `proposal.supersedes`, if it names an existing record.
    pub supersedes_target: Option<StateRecordFacts>,
    /// Resolved facts for `proposal.derivation.upstream_state_record_ids`, in
    /// citation order. Absent records are simply missing from this list.
    pub upstream_targets: Vec<StateRecordFacts>,
    /// Durable history the self and dream lanes need: current self entries,
    /// recent self applications, and the recent dream-memory count. `None`
    /// when the store could not answer; the self policy fails closed on it.
    pub history: Option<PolicyHistory>,
}

impl PolicyContext {
    /// Context for a proposal that cites no stored evidence. Such a proposal
    /// is rejected, so this is only useful for head-level tests.
    pub fn without_evidence(current_head: ContinuityHead, now: UtcTimestamp) -> Self {
        Self {
            current_head,
            now,
            evidence: EvidenceSnapshot::default(),
            supersedes_target: None,
            upstream_targets: Vec::new(),
            history: None,
        }
    }

    pub(crate) fn separation(&self) -> SeparationContext {
        SeparationContext {
            evidence: self.evidence.clone(),
            supersedes_target: self.supersedes_target.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("mutation policy backend error: {message}")]
    Backend { message: String },
}

pub trait MutationPolicy: Send + Sync {
    fn version(&self) -> PolicyVersion;

    fn decide(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> Result<MutationDecision, PolicyError>;
}

/// Deterministic allow/deny baseline. Not an LLM judge.
///
/// Wave 1 scope: structural, version, vocabulary, origin, writer-epoch and
/// predecessor checks. Wave 2 adds evidence existence, evidence ownership,
/// domain separation (Library/resource/derived content cannot become
/// first-party or self state) and correction/supersession target checks, all
/// delegated to [`check_domain_separation`]. Everything not explicitly
/// allowed is still rejected.
#[derive(Debug, Default, Clone, Copy)]
pub struct MutationPolicyV0;

impl MutationPolicyV0 {
    pub const VERSION: PolicyVersion = PolicyVersion(0);

    const fn supports(domain: MutationDomain, operation: MutationOperation) -> bool {
        matches!(
            (domain, operation),
            (MutationDomain::Episodic, MutationOperation::Capture)
                | (MutationDomain::Episodic, MutationOperation::Expire)
                | (MutationDomain::Relationship, MutationOperation::Fact)
                | (MutationDomain::Relationship, MutationOperation::Correction)
                | (MutationDomain::Episodic, MutationOperation::Derive)
                | (MutationDomain::Relationship, MutationOperation::Derive)
        )
    }

    /// Check a retention proposal against the policy-owned windows and the
    /// resolved evidence. The proposal may be *more* conservative than the
    /// policy (an earlier cutoff), never less.
    fn check_retention(
        proposal: &MutationProposal,
        evidence: &EvidenceSnapshot,
        now: UtcTimestamp,
    ) -> Result<(), (ReasonCode, String)> {
        let decision: RetentionDecision = serde_json::from_value(proposal.candidate.clone())
            .map_err(|e| {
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
        if decision.reason != RetentionReason::TtlExpired {
            return Err((
                ReasonCode::MalformedProposal,
                "retention policy v0 only accepts ttl_expired".to_owned(),
            ));
        }
        let cited: std::collections::BTreeSet<EvidenceId> =
            proposal.evidence_refs.iter().copied().collect();
        if cited != decision.closure_set() || proposal.evidence_refs.len() != decision.closure.len()
        {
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
                format!(
                    "proposal cutoff {} is later than the policy cutoff {}",
                    decision.cutoff.unix_millis(),
                    policy_cutoff.unix_millis()
                ),
            ));
        }
        for target in &decision.targets {
            let Some(facts) = evidence.get(*target) else {
                return Err((
                    ReasonCode::EvidenceNotFound,
                    format!("retention target {target} does not exist"),
                ));
            };
            if facts.individual_id != proposal.individual_id {
                return Err((
                    ReasonCode::EvidenceOwnerMismatch,
                    format!("retention target {target} belongs to another individual"),
                ));
            }
            if facts.deleted {
                return Err((
                    ReasonCode::RetentionTargetInvalid,
                    format!("retention target {target} was already deleted"),
                ));
            }
            if facts.retention_class != decision.retention_class {
                return Err((
                    ReasonCode::RetentionClassMismatch,
                    format!(
                        "retention target {target} is {} but the decision is {}",
                        facts.retention_class, decision.retention_class
                    ),
                ));
            }
            if facts.created_at.unix_millis() > decision.cutoff.unix_millis() {
                return Err((
                    ReasonCode::RetentionNotDue,
                    format!(
                        "retention target {target} was created at {} after cutoff {}",
                        facts.created_at.unix_millis(),
                        decision.cutoff.unix_millis()
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl MutationPolicy for MutationPolicyV0 {
    fn version(&self) -> PolicyVersion {
        Self::VERSION
    }

    fn decide(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> Result<MutationDecision, PolicyError> {
        let reject = |code, detail: String| {
            Ok(MutationDecision::reject(
                proposal,
                code,
                detail,
                Self::VERSION,
                context.now,
            ))
        };
        // A stale write is kept, not dropped (phase-3 W15).
        let quarantine = |code, detail: String| {
            Ok(MutationDecision::quarantine(
                proposal,
                code,
                detail,
                Self::VERSION,
                context.now,
            ))
        };

        if let Err(reason) = proposal.validate_structure() {
            return reject(ReasonCode::MalformedProposal, reason);
        }
        if proposal.individual_id != context.current_head.individual_id {
            return reject(
                ReasonCode::IndividualMismatch,
                format!(
                    "proposal targets {} but head belongs to {}",
                    proposal.individual_id, context.current_head.individual_id
                ),
            );
        }
        if proposal.policy_version != Self::VERSION {
            return reject(
                ReasonCode::PolicyVersionMismatch,
                format!(
                    "proposal was built for {} but this runtime enforces {}",
                    proposal.policy_version,
                    Self::VERSION
                ),
            );
        }
        // Dream-labelled content never passes the baseline policy, whatever
        // the operation: it is permanent internal generation that must travel
        // through the dream/self lane and be judged there (W14).
        if proposal.origin_class == OriginClass::Dream {
            return reject(
                ReasonCode::DreamRequiresPolicyV1,
                "dream content is internally generated and cannot be committed by the \
                 baseline policy"
                    .to_owned(),
            );
        }
        // Domain separation runs before the supported-operation check for the
        // self domain. "this evidence cannot support self state" stays the
        // accurate reason once self mutation is implemented, whereas
        // UNSUPPORTED_OPERATION would silently change meaning.
        if proposal.domain == MutationDomain::SelfModel
            && let Err(violation) = check_domain_separation(proposal, &context.separation())
        {
            return reject(violation.reason_code, violation.detail);
        }
        if !Self::supports(proposal.domain, proposal.operation) {
            return reject(
                ReasonCode::UnsupportedOperation,
                format!(
                    "{}.{} is not accepted by {}",
                    proposal.domain,
                    proposal.operation,
                    Self::VERSION
                ),
            );
        }
        // A relationship record (fact, correction, or derived belief) is
        // always about someone.
        if proposal.domain == MutationDomain::Relationship
            && proposal
                .subject_key
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            return reject(
                ReasonCode::MalformedProposal,
                "relationship proposal has no subject_key".to_owned(),
            );
        }
        if proposal.operation == MutationOperation::Derive {
            // A belief derives from upstream state, not from cited evidence.
            if let Err(violation) = check_belief_derivation(proposal, &context.upstream_targets) {
                return reject(violation.reason_code, violation.detail);
            }
        } else {
            // Evidence-derived records must cite external evidence that can
            // support the targeted domain.
            if proposal.evidence_refs.is_empty()
                || proposal.evidence_refs.iter().any(|e| e.is_nil())
            {
                return reject(
                    ReasonCode::MissingEvidence,
                    "proposal cites no valid evidence".to_owned(),
                );
            }
            if proposal.operation == MutationOperation::Expire
                && (proposal.subject_key.is_some() || proposal.supersedes.is_some())
            {
                return reject(
                    ReasonCode::MalformedProposal,
                    "an expiry proposal names no subject and no supersession target".to_owned(),
                );
            }
            if proposal.operation != MutationOperation::Expire
                && !proposal.origin_class.is_external_event()
            {
                return reject(
                    ReasonCode::OriginNotExternal,
                    format!(
                        "origin_class {} cannot be recorded as an external fact",
                        proposal.origin_class
                    ),
                );
            }
            if let Err(violation) = check_domain_separation(proposal, &context.separation()) {
                return reject(violation.reason_code, violation.detail);
            }
        }
        if proposal.operation == MutationOperation::Expire
            && let Err((code, detail)) =
                Self::check_retention(proposal, &context.evidence, context.now)
        {
            return reject(code, detail);
        }
        if proposal.requested_by.writer_epoch != context.current_head.writer_epoch {
            return quarantine(
                ReasonCode::StaleWriterEpoch,
                format!(
                    "writer {} is fenced; current is {}",
                    proposal.requested_by.writer_epoch, context.current_head.writer_epoch
                ),
            );
        }
        if proposal.expected_head != context.current_head.expected() {
            return quarantine(
                ReasonCode::StalePredecessor,
                format!(
                    "expected {}@{} but head is {}@{}",
                    proposal.expected_head.commit_id,
                    proposal.expected_head.generation,
                    context.current_head.commit_id,
                    context.current_head.generation
                ),
            );
        }
        Ok(MutationDecision::accept(
            proposal,
            Self::VERSION,
            context.now,
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::continuity::{Generation, WriterEpoch};
    use crate::evidence::{EvidenceFacts, EvidenceKind};
    use crate::ids::{BootId, CommitId, NodeId};
    use crate::memory::LifecycleState;

    use super::*;

    const UTTERANCE: EvidenceId = EvidenceId::from_u128(50);
    const PRIOR_FACT: MemoryId = MemoryId::from_u128(70);

    fn head() -> ContinuityHead {
        ContinuityHead {
            individual_id: IndividualId::from_u128(1),
            commit_id: CommitId::from_u128(10),
            generation: Generation(3),
            writer_epoch: WriterEpoch(2),
            updated_at: UtcTimestamp::from_unix_millis(0),
        }
    }

    fn proposal() -> MutationProposal {
        MutationProposal {
            proposal_id: ProposalId::from_u128(100),
            individual_id: IndividualId::from_u128(1),
            domain: MutationDomain::Relationship,
            operation: MutationOperation::Fact,
            subject_key: Some("user-fixture".to_owned()),
            candidate: serde_json::json!({ "preference": "ほうじ茶" }),
            expected_head: ExpectedHead {
                commit_id: CommitId::from_u128(10),
                generation: Generation(3),
            },
            evidence_refs: vec![UTTERANCE],
            supersedes: None,
            origin_class: OriginClass::Reported,
            derivation: None,
            requested_by: WriterIdentity {
                node_id: NodeId::from_u128(7),
                boot_id: BootId::from_u128(8),
                writer_epoch: WriterEpoch(2),
            },
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: "turn-1/draft-0".to_owned(),
            created_at: UtcTimestamp::from_unix_millis(0),
        }
    }

    /// The fixture utterance, owned by the individual under test.
    fn utterance_facts() -> EvidenceFacts {
        EvidenceFacts::standalone(
            UTTERANCE,
            IndividualId::from_u128(1),
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
        )
    }

    fn context() -> PolicyContext {
        PolicyContext {
            current_head: head(),
            now: UtcTimestamp::from_unix_millis(5),
            evidence: EvidenceSnapshot::new(vec![utterance_facts()]),
            supersedes_target: None,
            upstream_targets: Vec::new(),
            history: None,
        }
    }

    fn decide(p: &MutationProposal) -> MutationDecision {
        decide_with(p, &context())
    }

    fn decide_with(p: &MutationProposal, context: &PolicyContext) -> MutationDecision {
        MutationPolicyV0.decide(p, context).unwrap()
    }

    #[test]
    fn accepts_well_formed_relationship_fact() {
        let d = decide(&proposal());
        assert_eq!(d.disposition, Disposition::Accept);
        assert_eq!(d.reason_code, ReasonCode::Accepted);
        assert_eq!(d.policy_version, MutationPolicyV0::VERSION);
        assert_eq!(d.decided_at, UtcTimestamp::from_unix_millis(5));
    }

    type Mutate = Box<dyn Fn(&mut MutationProposal)>;

    #[test]
    fn rejection_table() {
        let cases: Vec<(&str, Mutate, ReasonCode)> = vec![
            (
                "nil proposal id",
                Box::new(|p| p.proposal_id = ProposalId::from_u128(0)),
                ReasonCode::MalformedProposal,
            ),
            (
                "empty idempotency key",
                Box::new(|p| p.idempotency_key = "  ".to_owned()),
                ReasonCode::MalformedProposal,
            ),
            (
                "other individual",
                Box::new(|p| p.individual_id = IndividualId::from_u128(2)),
                ReasonCode::IndividualMismatch,
            ),
            (
                "future policy version",
                Box::new(|p| p.policy_version = PolicyVersion(1)),
                ReasonCode::PolicyVersionMismatch,
            ),
            (
                "self domain fed from outside",
                Box::new(|p| p.domain = MutationDomain::SelfModel),
                ReasonCode::SelfDomainContamination,
            ),
            (
                "episodic correction is not supported",
                Box::new(|p| {
                    p.domain = MutationDomain::Episodic;
                    p.operation = MutationOperation::Correction;
                }),
                ReasonCode::UnsupportedOperation,
            ),
            (
                "correction without a target",
                Box::new(|p| p.operation = MutationOperation::Correction),
                ReasonCode::SupersedeTargetInvalid,
            ),
            (
                "fact that claims to supersede",
                Box::new(|p| p.supersedes = Some(PRIOR_FACT)),
                ReasonCode::MalformedProposal,
            ),
            (
                "evidence that does not exist",
                Box::new(|p| p.evidence_refs = vec![EvidenceId::from_u128(51)]),
                ReasonCode::EvidenceNotFound,
            ),
            (
                "no evidence",
                Box::new(|p| p.evidence_refs.clear()),
                ReasonCode::MissingEvidence,
            ),
            (
                "nil evidence",
                Box::new(|p| p.evidence_refs = vec![EvidenceId::from_u128(0)]),
                ReasonCode::MissingEvidence,
            ),
            (
                "dream origin",
                Box::new(|p| p.origin_class = OriginClass::Dream),
                ReasonCode::DreamRequiresPolicyV1,
            ),
            (
                "simulated origin",
                Box::new(|p| p.origin_class = OriginClass::Simulated),
                ReasonCode::OriginNotExternal,
            ),
            (
                "relationship without subject",
                Box::new(|p| p.subject_key = None),
                ReasonCode::MalformedProposal,
            ),
            (
                "old writer epoch",
                Box::new(|p| p.requested_by.writer_epoch = WriterEpoch(1)),
                ReasonCode::StaleWriterEpoch,
            ),
            (
                "stale generation",
                Box::new(|p| p.expected_head.generation = Generation(2)),
                ReasonCode::StalePredecessor,
            ),
            (
                "stale commit",
                Box::new(|p| p.expected_head.commit_id = CommitId::from_u128(9)),
                ReasonCode::StalePredecessor,
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut p = proposal();
            mutate(&mut p);
            let d = decide(&p);
            // A stale write is quarantined, not dropped (phase-3 W15); every
            // other refusal is a plain reject.
            let expected_disposition = match expected {
                ReasonCode::StaleWriterEpoch | ReasonCode::StalePredecessor => {
                    Disposition::Quarantine
                }
                _ => Disposition::Reject,
            };
            assert_eq!(d.disposition, expected_disposition, "{name}");
            assert_eq!(d.reason_code, expected, "{name}");
            assert!(d.detail.is_some(), "{name}");
        }
    }

    #[test]
    fn evidence_of_another_individual_is_rejected() {
        let mut context = context();
        context.evidence = EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            UTTERANCE,
            IndividualId::from_u128(2),
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
        )]);
        let decision = decide_with(&proposal(), &context);
        assert_eq!(decision.disposition, Disposition::Reject);
        assert_eq!(decision.reason_code, ReasonCode::EvidenceOwnerMismatch);
    }

    #[test]
    fn library_text_alone_cannot_create_a_relationship_fact() {
        let mut context = context();
        context.evidence = EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            UTTERANCE,
            IndividualId::from_u128(1),
            EvidenceKind::LibraryExcerpt,
            OriginClass::Reported,
        )]);
        let decision = decide_with(&proposal(), &context);
        assert_eq!(decision.reason_code, ReasonCode::EvidenceDomainMismatch);
    }

    #[test]
    fn a_user_preference_never_reaches_the_self_domain() {
        let mut p = proposal();
        p.domain = MutationDomain::SelfModel;
        let decision = decide(&p);
        assert_eq!(decision.disposition, Disposition::Reject);
        assert_eq!(decision.reason_code, ReasonCode::SelfDomainContamination);
    }

    #[test]
    fn relationship_correction_with_a_live_target_is_supported() {
        let mut p = proposal();
        p.operation = MutationOperation::Correction;
        p.supersedes = Some(PRIOR_FACT);
        let mut context = context();
        context.supersedes_target = Some(crate::memory::StateRecordFacts {
            state_record_id: PRIOR_FACT,
            individual_id: IndividualId::from_u128(1),
            domain: MutationDomain::Relationship,
            subject_key: Some("user-fixture".to_owned()),
            lifecycle_state: LifecycleState::Active,
        });
        assert_eq!(decide_with(&p, &context).disposition, Disposition::Accept);
    }

    #[test]
    fn episodic_capture_is_supported() {
        let mut p = proposal();
        p.domain = MutationDomain::Episodic;
        p.operation = MutationOperation::Capture;
        p.subject_key = None;
        assert_eq!(decide(&p).disposition, Disposition::Accept);
    }

    #[test]
    fn fingerprint_ignores_ids_and_evidence_order() {
        let a = proposal();
        let mut b = proposal();
        b.proposal_id = ProposalId::from_u128(101);
        b.created_at = UtcTimestamp::from_unix_millis(99);
        b.requested_by.boot_id = BootId::from_u128(9);
        assert_eq!(a.payload_fingerprint(), b.payload_fingerprint());

        let mut c = proposal();
        c.evidence_refs = vec![EvidenceId::from_u128(51), UTTERANCE];
        let mut d = proposal();
        d.evidence_refs = vec![UTTERANCE, EvidenceId::from_u128(51)];
        assert_eq!(c.payload_fingerprint(), d.payload_fingerprint());

        let mut f = proposal();
        f.supersedes = Some(PRIOR_FACT);
        assert_ne!(a.payload_fingerprint(), f.payload_fingerprint());

        let mut e = proposal();
        e.candidate = serde_json::json!({ "preference": "緑茶" });
        assert_ne!(a.payload_fingerprint(), e.payload_fingerprint());
    }

    #[test]
    fn vocabulary_round_trips() {
        for code in [
            ReasonCode::Accepted,
            ReasonCode::StalePredecessor,
            ReasonCode::StaleWriterEpoch,
            ReasonCode::MissingEvidence,
            ReasonCode::EvidenceNotFound,
            ReasonCode::EvidenceOwnerMismatch,
            ReasonCode::EvidenceDomainMismatch,
            ReasonCode::SelfDomainContamination,
            ReasonCode::SupersedeTargetInvalid,
            ReasonCode::EvidenceCorrected,
            ReasonCode::UnsupportedOperation,
            ReasonCode::PolicyVersionMismatch,
            ReasonCode::IndividualMismatch,
            ReasonCode::DuplicateProposalPayloadMismatch,
            ReasonCode::OriginNotExternal,
            ReasonCode::EvidenceDeleted,
            ReasonCode::RetentionNotDue,
            ReasonCode::RetentionClassMismatch,
            ReasonCode::RetentionClosureMismatch,
            ReasonCode::RetentionTargetInvalid,
            ReasonCode::BeliefCycle,
            ReasonCode::BeliefOrphan,
            ReasonCode::BeliefDomainMismatch,
            ReasonCode::DreamRequiresPolicyV1,
            ReasonCode::SelfRateLimited,
            ReasonCode::SelfMagnitudeExceeded,
            ReasonCode::SelfInvariantViolation,
            ReasonCode::SelfLedgerUnavailable,
            ReasonCode::MalformedProposal,
        ] {
            assert_eq!(code.as_str().parse::<ReasonCode>().unwrap(), code);
        }
        for operation in [
            MutationOperation::Capture,
            MutationOperation::Fact,
            MutationOperation::Correction,
            MutationOperation::Expire,
            MutationOperation::Derive,
        ] {
            assert_eq!(
                operation.as_str().parse::<MutationOperation>().unwrap(),
                operation
            );
        }
        assert_eq!(
            "self".parse::<MutationDomain>().unwrap(),
            MutationDomain::SelfModel
        );
        assert_eq!(
            serde_json::to_string(&MutationDomain::SelfModel).unwrap(),
            "\"self\""
        );
        assert!("persona".parse::<MutationDomain>().is_err());
        assert_eq!(
            "derive".parse::<MutationOperation>().unwrap(),
            MutationOperation::Derive
        );
    }

    mod derive_path {
        use super::*;
        use crate::belief::{DerivationProvenance, DerivationRule};
        use crate::memory::StateRecordFacts;

        const UPSTREAM: MemoryId = MemoryId::from_u128(70);

        fn upstream_facts(domain: MutationDomain, lifecycle: LifecycleState) -> StateRecordFacts {
            StateRecordFacts {
                state_record_id: UPSTREAM,
                individual_id: IndividualId::from_u128(1),
                domain,
                subject_key: Some("user-fixture".to_owned()),
                lifecycle_state: lifecycle,
            }
        }

        fn derive_proposal() -> MutationProposal {
            let mut p = proposal();
            p.operation = MutationOperation::Derive;
            p.evidence_refs = Vec::new();
            p.origin_class = OriginClass::Inferred;
            p.derivation = Some(DerivationProvenance {
                rule: DerivationRule::Inference,
                upstream_state_record_ids: vec![UPSTREAM],
            });
            p
        }

        fn context_with(targets: Vec<StateRecordFacts>) -> PolicyContext {
            PolicyContext {
                upstream_targets: targets,
                ..context()
            }
        }

        #[test]
        fn accepts_a_relationship_belief_over_a_current_upstream() {
            let p = derive_proposal();
            let ctx = context_with(vec![upstream_facts(
                MutationDomain::Relationship,
                LifecycleState::Active,
            )]);
            let d = decide_with(&p, &ctx);
            assert_eq!(d.disposition, Disposition::Accept);
            assert_eq!(d.reason_code, ReasonCode::Accepted);
        }

        #[test]
        fn a_belief_is_state_derived_so_empty_evidence_does_not_reject() {
            let p = derive_proposal();
            // The default context snapshot is still non-empty; make it empty to
            // prove the derive path never consults evidence.
            let mut ctx = context_with(vec![upstream_facts(
                MutationDomain::Relationship,
                LifecycleState::Active,
            )]);
            ctx.evidence = EvidenceSnapshot::default();
            assert_eq!(decide_with(&p, &ctx).disposition, Disposition::Accept);
        }

        #[test]
        fn derive_without_provenance_is_malformed() {
            let mut p = derive_proposal();
            p.derivation = None;
            let d = decide_with(&p, &context());
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::MalformedProposal);
        }

        #[test]
        fn derive_citing_an_unknown_upstream_is_an_orphan() {
            let p = derive_proposal();
            let d = decide_with(&p, &context_with(Vec::new()));
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::BeliefOrphan);
        }

        #[test]
        fn derive_citing_a_superseded_upstream_is_an_orphan() {
            let p = derive_proposal();
            let ctx = context_with(vec![upstream_facts(
                MutationDomain::Relationship,
                LifecycleState::Superseded,
            )]);
            let d = decide_with(&p, &ctx);
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::BeliefOrphan);
        }

        #[test]
        fn a_dream_belief_is_routed_away_from_the_baseline_policy() {
            // A derive proposal is the one operation the baseline policy would
            // otherwise accept with a non-external origin. Dream content is
            // still refused: only the dream/self lane may judge it (W14).
            let mut p = derive_proposal();
            p.origin_class = OriginClass::Dream;
            let ctx = context_with(vec![upstream_facts(
                MutationDomain::Relationship,
                LifecycleState::Active,
            )]);
            let d = decide_with(&p, &ctx);
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::DreamRequiresPolicyV1);
        }

        #[test]
        fn derive_across_domains_is_rejected() {
            let p = derive_proposal();
            let ctx = context_with(vec![upstream_facts(
                MutationDomain::Episodic,
                LifecycleState::Active,
            )]);
            let d = decide_with(&p, &ctx);
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::BeliefDomainMismatch);
        }

        #[test]
        fn a_fact_carrying_provenance_is_malformed() {
            let mut p = proposal();
            p.derivation = Some(DerivationProvenance {
                rule: DerivationRule::Inference,
                upstream_state_record_ids: vec![UPSTREAM],
            });
            let d = decide_with(&p, &context());
            assert_eq!(d.disposition, Disposition::Reject);
            assert_eq!(d.reason_code, ReasonCode::MalformedProposal);
        }

        #[test]
        fn validate_structure_ties_provenance_to_the_derive_operation() {
            let p = derive_proposal();
            assert_eq!(p.validate_structure(), Ok(()));

            let mut without = p.clone();
            without.derivation = None;
            assert!(without.validate_structure().is_err());

            let mut fact_with = proposal();
            fact_with.derivation = Some(DerivationProvenance {
                rule: DerivationRule::Abstraction,
                upstream_state_record_ids: vec![UPSTREAM],
            });
            assert!(fact_with.validate_structure().is_err());

            let mut empty_upstream = derive_proposal();
            empty_upstream
                .derivation
                .as_mut()
                .unwrap()
                .upstream_state_record_ids = Vec::new();
            assert!(empty_upstream.validate_structure().is_err());

            // A belief is state-derived, so it must not cite evidence, and it
            // must never claim to be an external event.
            let mut citing_evidence = derive_proposal();
            citing_evidence.evidence_refs = vec![UTTERANCE];
            assert!(citing_evidence.validate_structure().is_err());

            let mut external_origin = derive_proposal();
            external_origin.origin_class = OriginClass::Reported;
            assert!(external_origin.validate_structure().is_err());
        }

        #[test]
        fn derive_is_allowed_in_relationship_and_episodic_domains_only() {
            for domain in [MutationDomain::Relationship, MutationDomain::Episodic] {
                assert!(MutationPolicyV0::supports(
                    domain,
                    MutationOperation::Derive
                ));
            }
            // Derive is not accepted in the self domain: self-domain records
            // are never derived from upstream state (W12 boundary).
            assert!(!MutationPolicyV0::supports(
                MutationDomain::SelfModel,
                MutationOperation::Derive
            ));
        }
    }
}

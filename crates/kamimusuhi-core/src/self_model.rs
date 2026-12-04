//! Autonomous, conservative self-domain mutation (phase-3 W14).
//!
//! `MutationDomain::SelfModel` used to be a boundary with no writer. This
//! module opens it under an operator decision: the individual may revise its
//! own canonical self model **without a human approval gate**, but only
//! through a typed proposal that passes a deliberately narrow policy:
//!
//! - the change is internally generated (`OriginClass::Dream`, never an
//!   observed/reported event) and carries a permanent internal-generation
//!   label in its payload;
//! - every cited evidence record is internal (`Reflection`/`AgentUtterance`
//!   *and* internally originated), so user speech, Library text or resource
//!   output can never become a statement about the self — the
//!   `SELF_DOMAIN_CONTAMINATION` boundary is unchanged;
//! - the change is rate-limited (applications per window) and bounded in
//!   magnitude (per application and cumulative per window);
//! - structural invariants hold: the change actually changes content, the
//!   declared magnitude equals the recomputed one, identity anchors are not
//!   silently rewritten, and a rollback must name the record it restores.
//!
//! Every accepted change is audited by the store (`self.mutation_applied`,
//! `self.mutation_rolled_back`). A continuity-regression signal detected after
//! application is repaired by [`SelfMutationPolicyV1`]-approved *rollback
//! corrections*, which are exempt from the rate bound because refusing to undo
//! a regression would be the unsafe direction.
//!
//! Nothing here writes state: the module only decides, and the Continuity
//! Kernel performs the activation.

use serde::{Deserialize, Serialize};

use crate::c0::{SELF_ENTRY_MAX_BYTES, SELF_KEY_MAX_BYTES, SELF_MAX_EVIDENCE_REFS, SelfField};
use crate::domain_separation::check_domain_separation;
use crate::evidence::EvidenceKind;
use crate::ids::{MemoryId, PolicyVersion, ProposalId};
use crate::mutation::{
    MutationDecision, MutationDomain, MutationOperation, MutationPolicy, MutationPolicyV0,
    MutationProposal, OriginClass, PolicyContext, PolicyError, ReasonCode,
};
use crate::time::UtcTimestamp;

/// Payload schema for one canonical self-domain record.
pub const SELF_MODEL_SCHEMA: &str = "self_model/v1";

/// Origin label a self record must carry forever: this content was produced
/// by the individual interpreting itself, not observed in the world.
pub const SELF_INTERNAL_ORIGIN: &str = "dream";

/// Default policy window: one day.
pub const SELF_WINDOW_MILLIS: i64 = 24 * 60 * 60 * 1_000;
/// At most this many forward self revisions per window.
pub const SELF_MAX_APPLICATIONS_PER_WINDOW: usize = 2;
/// At most this much cumulative change per window (leaf-distance units).
pub const SELF_MAX_MAGNITUDE_PER_WINDOW: u32 = 6;
/// At most this much change in one application.
pub const SELF_MAX_MAGNITUDE_PER_APPLICATION: u32 = 4;
/// At most this many dream-labelled memory beliefs may be current at once.
pub const SELF_MAX_DREAM_MEMORIES: usize = 8;
/// Hard ceiling on a measured change; also stops aggregate recursion.
const SELF_MAGNITUDE_CAP: u32 = 64;

/// The bounded-change budget of the autonomous self policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfPolicyLimits {
    pub window_millis: i64,
    pub max_applications_per_window: usize,
    pub max_magnitude_per_window: u32,
    pub max_magnitude_per_application: u32,
    pub max_dream_memories: usize,
}

impl Default for SelfPolicyLimits {
    fn default() -> Self {
        Self {
            window_millis: SELF_WINDOW_MILLIS,
            max_applications_per_window: SELF_MAX_APPLICATIONS_PER_WINDOW,
            max_magnitude_per_window: SELF_MAX_MAGNITUDE_PER_WINDOW,
            max_magnitude_per_application: SELF_MAX_MAGNITUDE_PER_APPLICATION,
            max_dream_memories: SELF_MAX_DREAM_MEMORIES,
        }
    }
}

/// One current canonical self entry, as the policy is allowed to see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfModelEntry {
    pub state_record_id: MemoryId,
    pub field: String,
    pub key: Option<String>,
    pub value: serde_json::Value,
    pub rollback: bool,
}

/// One prior self-domain application inside the ledger the policy reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfMutationApplication {
    pub proposal_id: ProposalId,
    pub state_record_id: MemoryId,
    pub field: String,
    pub key: Option<String>,
    pub magnitude: u32,
    pub applied_at: UtcTimestamp,
}

/// Durable policy input the store resolves before the decision. Payload-free
/// except for the individual's own declared self values, which the policy must
/// compare to bound a change. External evidence never reaches the self domain,
/// and no external text is used for any decision here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyHistory {
    /// Current self entries (lifecycle `active`), in canonical order.
    pub self_entries: Vec<SelfModelEntry>,
    /// Prior self applications, newest last, ascending by `applied_at`.
    pub self_applications: Vec<SelfMutationApplication>,
    /// Current dream-labelled memory beliefs (episodic/relationship).
    pub recent_dream_memories: usize,
}

impl PolicyHistory {
    /// The current entry for `(field, key)`, if any.
    pub fn self_entry(&self, field: &str, key: Option<&str>) -> Option<&SelfModelEntry> {
        self.self_entries
            .iter()
            .find(|entry| entry.field == field && entry.key.as_deref() == key)
    }

    /// Prior applications inside the policy window ending at `now`.
    pub fn applications_in_window(
        &self,
        now: UtcTimestamp,
        window_millis: i64,
    ) -> impl Iterator<Item = &SelfMutationApplication> {
        let cutoff = now.unix_millis() - window_millis;
        self.self_applications
            .iter()
            .filter(move |application| application.applied_at.unix_millis() > cutoff)
    }
}

/// Typed payload of one canonical self-domain proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelfModelCandidate {
    /// Always [`SELF_MODEL_SCHEMA`].
    pub schema: String,
    /// One of the [`SelfField`] vocabulary strings.
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub value: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Structural change magnitude, recomputed and checked by the policy.
    pub magnitude: u32,
    /// Permanent internal-generation label.
    pub internal_generated: bool,
    /// Always [`SELF_INTERNAL_ORIGIN`].
    pub origin: String,
    /// A rollback restores a prior value instead of asserting a new one.
    pub rollback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_state_record_id: Option<MemoryId>,
    /// Why the dream/continuity lane proposed the change (audited).
    pub reason: String,
}

impl SelfModelCandidate {
    pub fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        serde_json::from_value(value.clone())
            .map_err(|e| format!("self-model candidate is not a typed self change: {e}"))
    }

    pub fn to_value(&self) -> Result<serde_json::Value, String> {
        serde_json::to_value(self).map_err(|e| format!("serialize self-model candidate: {e}"))
    }

    /// Structural validation independent of any store.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SELF_MODEL_SCHEMA {
            return Err(format!("self-model schema must be {SELF_MODEL_SCHEMA}"));
        }
        if self.field.parse::<SelfField>().is_err() {
            return Err(format!("{:?} is not a self-model field", self.field));
        }
        if let Some(key) = &self.key {
            if key.trim() != key || key.is_empty() {
                return Err("self-model key must be trimmed and non-empty".to_owned());
            }
            if key.len() > SELF_KEY_MAX_BYTES {
                return Err(format!("self-model key exceeds {SELF_KEY_MAX_BYTES} bytes"));
            }
        }
        let size = serde_json::to_vec(&self.value)
            .map_err(|e| format!("self-model value is not serializable: {e}"))?
            .len();
        if size > SELF_ENTRY_MAX_BYTES {
            return Err(format!(
                "self-model value exceeds {SELF_ENTRY_MAX_BYTES} bytes"
            ));
        }
        if let Some(confidence) = self.confidence
            && !(0.0..=1.0).contains(&confidence)
        {
            return Err("self-model confidence must be in [0, 1]".to_owned());
        }
        if !self.internal_generated || self.origin != SELF_INTERNAL_ORIGIN {
            return Err(
                "self-model content must carry the permanent internal-generation label".to_owned(),
            );
        }
        if self.reason.trim().is_empty() {
            return Err("self-model change must record a reason".to_owned());
        }
        Ok(())
    }
}

fn leaf_count(value: &serde_json::Value) -> u32 {
    use serde_json::Value;
    match value {
        Value::Object(map) => map.values().map(leaf_count).sum(),
        Value::Array(items) => items.iter().map(leaf_count).sum(),
        _ => 1,
    }
}

fn magnitude_between(old: &serde_json::Value, new: &serde_json::Value) -> u32 {
    use serde_json::Value;
    if old == new {
        return 0;
    }
    let budget = SELF_MAGNITUDE_CAP;
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            let mut total = 0u32;
            for (key, value) in old {
                match new.get(key) {
                    Some(next) => total = total.saturating_add(magnitude_between(value, next)),
                    None => total = total.saturating_add(1).saturating_add(leaf_count(value)),
                }
                if total >= budget {
                    return budget;
                }
            }
            for (key, value) in new {
                if !old.contains_key(key) {
                    total = total.saturating_add(1).saturating_add(leaf_count(value));
                }
                if total >= budget {
                    return budget;
                }
            }
            total
        }
        (Value::Array(old), Value::Array(new)) => {
            let mut total = 0u32;
            for index in 0..old.len().max(new.len()) {
                match (old.get(index), new.get(index)) {
                    (Some(value), Some(next)) => {
                        total = total.saturating_add(magnitude_between(value, next))
                    }
                    (Some(value), None) | (None, Some(value)) => {
                        total = total.saturating_add(1).saturating_add(leaf_count(value))
                    }
                    (None, None) => {}
                }
                if total >= budget {
                    return budget;
                }
            }
            total
        }
        _ => 1,
    }
}

/// Deterministic structural distance between a prior value and the proposed
/// one, counted in changed leaves. `None` prior means the value is new, so its
/// whole leaf count is the change.
pub fn change_magnitude(prior: Option<&serde_json::Value>, next: &serde_json::Value) -> u32 {
    match prior {
        Some(prior) => magnitude_between(prior, next).min(SELF_MAGNITUDE_CAP),
        None => leaf_count(next).min(SELF_MAGNITUDE_CAP),
    }
}

/// The dream/self policy lane. Non-self, non-dream proposals are delegated to
/// [`MutationPolicyV0`] unchanged, so the conservative baseline still governs
/// every ordinary mutation.
#[derive(Debug, Clone, Default)]
pub struct SelfMutationPolicyV1 {
    pub limits: SelfPolicyLimits,
}

impl SelfMutationPolicyV1 {
    pub const VERSION: PolicyVersion = PolicyVersion(1);

    pub fn with_limits(limits: SelfPolicyLimits) -> Self {
        Self { limits }
    }

    fn authority(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> Option<(ReasonCode, String)> {
        if proposal.requested_by.writer_epoch != context.current_head.writer_epoch {
            return Some((
                ReasonCode::StaleWriterEpoch,
                format!(
                    "writer {} is fenced; current is {}",
                    proposal.requested_by.writer_epoch, context.current_head.writer_epoch
                ),
            ));
        }
        if proposal.expected_head != context.current_head.expected() {
            return Some((
                ReasonCode::StalePredecessor,
                format!(
                    "expected {}@{} but head is {}@{}",
                    proposal.expected_head.commit_id,
                    proposal.expected_head.generation,
                    context.current_head.commit_id,
                    context.current_head.generation
                ),
            ));
        }
        None
    }

    /// How an authority failure is dispositioned: a stale write is
    /// quarantined, not silently dropped (phase-3 W15).
    fn authority_decision(
        proposal: &MutationProposal,
        code: ReasonCode,
        detail: String,
        context: &PolicyContext,
    ) -> MutationDecision {
        MutationDecision::quarantine(proposal, code, detail, Self::VERSION, context.now)
    }

    /// Decide a `SelfModel` proposal.
    fn decide_self(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> MutationDecision {
        let reject = |code, detail: String| {
            MutationDecision::reject(proposal, code, detail, Self::VERSION, context.now)
        };

        if let Err(reason) = proposal.validate_structure() {
            return reject(ReasonCode::MalformedProposal, reason);
        }
        if proposal.individual_id != context.current_head.individual_id {
            return reject(
                ReasonCode::IndividualMismatch,
                "self proposal targets another individual".to_owned(),
            );
        }
        if proposal.policy_version != Self::VERSION {
            return reject(
                ReasonCode::PolicyVersionMismatch,
                format!(
                    "self proposal was built for {} but the self lane enforces {}",
                    proposal.policy_version,
                    Self::VERSION
                ),
            );
        }
        // The outside can never become a statement about the self.
        if proposal.origin_class.is_external_event() {
            return reject(
                ReasonCode::SelfDomainContamination,
                format!(
                    "origin_class {} cannot become self state",
                    proposal.origin_class
                ),
            );
        }
        if proposal.subject_key.is_some() {
            return reject(
                ReasonCode::SelfInvariantViolation,
                "a self proposal names no subject: the subject is the individual".to_owned(),
            );
        }
        if !matches!(
            proposal.operation,
            MutationOperation::Fact | MutationOperation::Correction
        ) {
            return reject(
                ReasonCode::UnsupportedOperation,
                format!(
                    "self.{} is not accepted by the self policy",
                    proposal.operation
                ),
            );
        }
        if proposal.evidence_refs.is_empty() || proposal.evidence_refs.iter().any(|e| e.is_nil()) {
            return reject(
                ReasonCode::MissingEvidence,
                "self proposal cites no valid internal evidence".to_owned(),
            );
        }
        if let Err(violation) = check_domain_separation(proposal, &context.separation()) {
            return reject(violation.reason_code, violation.detail);
        }
        // Domain separation already restricts the *kind*; the dream lane also
        // requires that the record itself is internally generated.
        for evidence_id in &proposal.evidence_refs {
            let Some(facts) = context.evidence.get(*evidence_id) else {
                return reject(
                    ReasonCode::EvidenceNotFound,
                    format!("cited evidence {evidence_id} does not exist"),
                );
            };
            if facts.origin_class.is_external_event() {
                return reject(
                    ReasonCode::SelfDomainContamination,
                    format!(
                        "evidence {evidence_id} was observed in the world, not generated internally"
                    ),
                );
            }
            if !matches!(
                facts.kind,
                EvidenceKind::Reflection | EvidenceKind::AgentUtterance
            ) {
                return reject(
                    ReasonCode::SelfDomainContamination,
                    format!(
                        "evidence {evidence_id} of kind {} cannot support the self domain",
                        facts.kind
                    ),
                );
            }
        }

        let candidate = match SelfModelCandidate::from_value(&proposal.candidate) {
            Ok(candidate) => candidate,
            Err(reason) => return reject(ReasonCode::SelfInvariantViolation, reason),
        };
        if let Err(reason) = candidate.validate() {
            return reject(ReasonCode::SelfInvariantViolation, reason);
        }

        let Some(history) = &context.history else {
            return reject(
                ReasonCode::SelfLedgerUnavailable,
                "the store did not supply the self-domain ledger".to_owned(),
            );
        };

        let current = history.self_entry(&candidate.field, candidate.key.as_deref());
        let computed = change_magnitude(current.map(|entry| &entry.value), &candidate.value);
        if computed == 0 {
            return reject(
                ReasonCode::SelfInvariantViolation,
                "self change has no content change".to_owned(),
            );
        }
        if candidate.magnitude != computed {
            return reject(
                ReasonCode::SelfInvariantViolation,
                format!(
                    "declared magnitude {} does not match the recomputed {computed}",
                    candidate.magnitude
                ),
            );
        }

        if candidate.rollback {
            if proposal.operation != MutationOperation::Correction {
                return reject(
                    ReasonCode::SelfInvariantViolation,
                    "a rollback must be a self correction".to_owned(),
                );
            }
            let Some(target) = proposal.supersedes else {
                return reject(
                    ReasonCode::SelfInvariantViolation,
                    "a rollback must name the record it supersedes".to_owned(),
                );
            };
            let Some(current) = current else {
                return reject(
                    ReasonCode::SelfInvariantViolation,
                    "a rollback has no current self record to restore".to_owned(),
                );
            };
            if current.state_record_id != target {
                return reject(
                    ReasonCode::SelfInvariantViolation,
                    "a rollback must supersede the current self record".to_owned(),
                );
            }
            if let Some(restored) = candidate.restored_state_record_id
                && !history.self_applications.iter().any(|application| {
                    application.state_record_id == restored
                        && application.field == candidate.field
                        && application.key == candidate.key
                })
            {
                return reject(
                    ReasonCode::SelfInvariantViolation,
                    format!("{restored} is not a prior self value of this field"),
                );
            }
        } else if is_identity_rewrite(&candidate, current) {
            // Identity is continuity anchor material: an autonomous revision
            // may add keys but must not silently replace an established one.
            return reject(
                ReasonCode::SelfInvariantViolation,
                "identity anchors are not autonomously rewritten".to_owned(),
            );
        }

        if !candidate.rollback {
            let window: Vec<&SelfMutationApplication> = history
                .applications_in_window(context.now, self.limits.window_millis)
                .collect();
            if window.len() >= self.limits.max_applications_per_window {
                return reject(
                    ReasonCode::SelfRateLimited,
                    format!(
                        "{} self applications in the window (max {})",
                        window.len(),
                        self.limits.max_applications_per_window
                    ),
                );
            }
            if computed > self.limits.max_magnitude_per_application {
                return reject(
                    ReasonCode::SelfMagnitudeExceeded,
                    format!(
                        "change magnitude {computed} exceeds the per-application bound {}",
                        self.limits.max_magnitude_per_application
                    ),
                );
            }
            let used: u32 = window.iter().map(|application| application.magnitude).sum();
            if used.saturating_add(computed) > self.limits.max_magnitude_per_window {
                return reject(
                    ReasonCode::SelfMagnitudeExceeded,
                    format!(
                        "window change magnitude {} + {computed} exceeds {}",
                        used, self.limits.max_magnitude_per_window
                    ),
                );
            }
        }

        if let Some((code, detail)) = self.authority(proposal, context) {
            // A stale write is quarantined, not dropped (phase-3 W15).
            return Self::authority_decision(proposal, code, detail, context);
        }
        MutationDecision::accept(proposal, Self::VERSION, context.now)
    }

    /// Decide a dream-labelled *memory* proposal (episodic/relationship
    /// belief). Dream content is permanently internal, so it may only become a
    /// derived belief, never a raw record of something that happened.
    fn decide_dream(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> MutationDecision {
        let reject = |code, detail: String| {
            MutationDecision::reject(proposal, code, detail, Self::VERSION, context.now)
        };

        if let Err(reason) = proposal.validate_structure() {
            return reject(ReasonCode::MalformedProposal, reason);
        }
        if proposal.individual_id != context.current_head.individual_id {
            return reject(
                ReasonCode::IndividualMismatch,
                "dream proposal targets another individual".to_owned(),
            );
        }
        if proposal.policy_version != Self::VERSION {
            return reject(
                ReasonCode::PolicyVersionMismatch,
                format!(
                    "dream proposal was built for {} but the dream lane enforces {}",
                    proposal.policy_version,
                    Self::VERSION
                ),
            );
        }
        if proposal.operation != MutationOperation::Derive {
            return reject(
                ReasonCode::UnsupportedOperation,
                "dream content may only become a derived belief".to_owned(),
            );
        }
        if !dream_label_present(&proposal.candidate) {
            return reject(
                ReasonCode::MalformedProposal,
                "dream proposal lacks the permanent internal-generation label".to_owned(),
            );
        }
        let Some(derivation) = &proposal.derivation else {
            return reject(
                ReasonCode::MalformedProposal,
                "dream belief has no derivation provenance".to_owned(),
            );
        };
        if derivation.upstream_state_record_ids.len() < 2 {
            return reject(
                ReasonCode::SelfInvariantViolation,
                "a dream recombination needs at least two sources".to_owned(),
            );
        }
        let mut unique = derivation.upstream_state_record_ids.clone();
        unique.sort();
        unique.dedup();
        if unique.len() != derivation.upstream_state_record_ids.len() {
            return reject(
                ReasonCode::MalformedProposal,
                "dream recombination names a source twice".to_owned(),
            );
        }
        if let Err(violation) =
            crate::domain_separation::check_belief_derivation(proposal, &context.upstream_targets)
        {
            return reject(violation.reason_code, violation.detail);
        }
        let Some(history) = &context.history else {
            return reject(
                ReasonCode::SelfLedgerUnavailable,
                "the store did not supply the dream ledger".to_owned(),
            );
        };
        if history.recent_dream_memories >= self.limits.max_dream_memories {
            return reject(
                ReasonCode::SelfRateLimited,
                format!(
                    "{} dream beliefs are current (max {})",
                    history.recent_dream_memories, self.limits.max_dream_memories
                ),
            );
        }
        if let Some((code, detail)) = self.authority(proposal, context) {
            // A stale write is quarantined, not dropped (phase-3 W15).
            return Self::authority_decision(proposal, code, detail, context);
        }
        MutationDecision::accept(proposal, Self::VERSION, context.now)
    }
}

fn is_identity_rewrite(candidate: &SelfModelCandidate, current: Option<&SelfModelEntry>) -> bool {
    if candidate.field != SelfField::Identity.as_str() {
        return false;
    }
    let Some(current) = current else {
        return false;
    };
    current.value != candidate.value
}

/// Whether a dream proposal's payload carries the permanent internal label.
pub fn dream_label_present(candidate: &serde_json::Value) -> bool {
    candidate
        .get("internal_generated")
        .and_then(|v| v.as_bool())
        == Some(true)
        && candidate.get("origin_class").and_then(|v| v.as_str()) == Some("dream")
        && candidate.get("via").and_then(|v| v.as_str()) == Some("dream")
}

impl MutationPolicy for SelfMutationPolicyV1 {
    fn version(&self) -> PolicyVersion {
        Self::VERSION
    }

    fn decide(
        &self,
        proposal: &MutationProposal,
        context: &PolicyContext,
    ) -> Result<MutationDecision, PolicyError> {
        if proposal.domain == MutationDomain::SelfModel {
            return Ok(self.decide_self(proposal, context));
        }
        if proposal.origin_class == OriginClass::Dream {
            return Ok(self.decide_dream(proposal, context));
        }
        MutationPolicyV0.decide(proposal, context)
    }
}

/// Build the policy input a self-aware store hands to the kernel. Kept here so
/// the store and tests agree on how a ledger becomes policy facts.
pub fn history_from_parts(
    self_entries: Vec<SelfModelEntry>,
    self_applications: Vec<SelfMutationApplication>,
    recent_dream_memories: usize,
) -> PolicyHistory {
    PolicyHistory {
        self_entries,
        self_applications,
        recent_dream_memories,
    }
}

/// The maximum number of self entries the self model may grow to; exposed so
/// the runtime can bound a projection without duplicating the constant.
pub const SELF_MODEL_MAX_ENTRIES: usize = crate::c0::SELF_MAX_ENTRIES;

/// The maximum number of internally generated evidence records one self
/// proposal may cite.
pub const SELF_MODEL_MAX_EVIDENCE_REFS: usize = SELF_MAX_EVIDENCE_REFS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::continuity::{ExpectedHead, Generation, WriterEpoch, WriterIdentity};
    use crate::evidence::{EvidenceFacts, EvidenceSnapshot};
    use crate::ids::{BootId, CommitId, EvidenceId, IndividualId, NodeId};
    use crate::mutation::Disposition;

    const FIELD: &str = "values";
    const REFLECTION: EvidenceId = EvidenceId::from_u128(50);
    const PRIOR: MemoryId = MemoryId::from_u128(70);

    fn head() -> crate::continuity::ContinuityHead {
        crate::continuity::ContinuityHead {
            individual_id: IndividualId::from_u128(1),
            commit_id: CommitId::from_u128(10),
            generation: Generation(3),
            writer_epoch: WriterEpoch(2),
            updated_at: UtcTimestamp::from_unix_millis(0),
        }
    }

    fn evidence() -> EvidenceFacts {
        EvidenceFacts::standalone(
            REFLECTION,
            IndividualId::from_u128(1),
            EvidenceKind::Reflection,
            OriginClass::Dream,
        )
    }

    fn candidate(value: serde_json::Value, magnitude: u32) -> serde_json::Value {
        SelfModelCandidate {
            schema: SELF_MODEL_SCHEMA.to_owned(),
            field: FIELD.to_owned(),
            key: Some("honesty".to_owned()),
            value,
            confidence: Some(0.8),
            magnitude,
            internal_generated: true,
            origin: SELF_INTERNAL_ORIGIN.to_owned(),
            rollback: false,
            restored_state_record_id: None,
            reason: "dream/recombination".to_owned(),
        }
        .to_value()
        .unwrap()
    }

    fn proposal() -> MutationProposal {
        MutationProposal {
            proposal_id: ProposalId::from_u128(100),
            individual_id: IndividualId::from_u128(1),
            domain: MutationDomain::SelfModel,
            operation: MutationOperation::Fact,
            subject_key: None,
            candidate: candidate(serde_json::json!("still honest"), 1),
            expected_head: ExpectedHead {
                commit_id: CommitId::from_u128(10),
                generation: Generation(3),
            },
            evidence_refs: vec![REFLECTION],
            supersedes: None,
            origin_class: OriginClass::Dream,
            derivation: None,
            requested_by: WriterIdentity {
                node_id: NodeId::from_u128(7),
                boot_id: BootId::from_u128(8),
                writer_epoch: WriterEpoch(2),
            },
            policy_version: SelfMutationPolicyV1::VERSION,
            idempotency_key: "self/1".to_owned(),
            created_at: UtcTimestamp::from_unix_millis(0),
        }
    }

    fn context_with(history: Option<PolicyHistory>) -> PolicyContext {
        PolicyContext {
            current_head: head(),
            now: UtcTimestamp::from_unix_millis(1_000),
            evidence: EvidenceSnapshot::new(vec![evidence()]),
            supersedes_target: None,
            upstream_targets: Vec::new(),
            history,
        }
    }

    fn decide(p: &MutationProposal, history: Option<PolicyHistory>) -> MutationDecision {
        SelfMutationPolicyV1::default()
            .decide(p, &context_with(history))
            .unwrap()
    }

    #[test]
    fn an_internally_generated_bounded_self_change_is_accepted_without_approval() {
        let decision = decide(&proposal(), Some(PolicyHistory::default()));
        assert_eq!(decision.disposition, Disposition::Accept, "{decision:?}");
        assert_eq!(decision.policy_version, SelfMutationPolicyV1::VERSION);
    }

    #[test]
    fn the_self_ledger_is_required_and_absence_fails_closed() {
        let decision = decide(&proposal(), None);
        assert_eq!(decision.disposition, Disposition::Reject);
        assert_eq!(decision.reason_code, ReasonCode::SelfLedgerUnavailable);
    }

    #[test]
    fn rate_limit_and_magnitude_bounds_reject() {
        let now = UtcTimestamp::from_unix_millis(1_000);
        let recent = |magnitude: u32| SelfMutationApplication {
            proposal_id: ProposalId::from_u128(200),
            state_record_id: MemoryId::from_u128(300),
            field: FIELD.to_owned(),
            key: Some("honesty".to_owned()),
            magnitude,
            applied_at: UtcTimestamp::from_unix_millis(now.unix_millis() - 10),
        };
        // Two applications in the window: the third is rate-limited.
        let history = PolicyHistory {
            self_applications: vec![recent(1), recent(1)],
            ..PolicyHistory::default()
        };
        let decision = decide(&proposal(), Some(history));
        assert_eq!(decision.reason_code, ReasonCode::SelfRateLimited);

        // A single application whose magnitude would blow the window bound.
        let history = PolicyHistory {
            self_applications: vec![recent(6)],
            ..PolicyHistory::default()
        };
        let decision = decide(
            &proposal_with_candidate(candidate(serde_json::json!("still honest"), 1)),
            Some(history),
        );
        assert_eq!(decision.reason_code, ReasonCode::SelfMagnitudeExceeded);

        // One application larger than the per-application bound.
        let mut p = proposal();
        p.candidate = candidate(serde_json::json!(["a", "b", "c", "d", "e", "f"]), 6);
        let decision = decide(&p, Some(PolicyHistory::default()));
        assert_eq!(decision.reason_code, ReasonCode::SelfMagnitudeExceeded);

        // Applications older than the window do not count.
        let mut old = recent(5);
        old.applied_at = UtcTimestamp::from_unix_millis(0);
        let history = PolicyHistory {
            self_applications: vec![old],
            ..PolicyHistory::default()
        };
        assert_eq!(
            decide(&proposal(), Some(history)).disposition,
            Disposition::Accept
        );
    }

    fn proposal_with_candidate(candidate: serde_json::Value) -> MutationProposal {
        let mut p = proposal();
        p.candidate = candidate;
        p
    }

    #[test]
    fn invariant_violations_are_rejected() {
        // Declared magnitude that does not match the recomputed change.
        let decision = decide(
            &proposal_with_candidate(candidate(serde_json::json!("still honest"), 2)),
            Some(PolicyHistory::default()),
        );
        assert_eq!(decision.reason_code, ReasonCode::SelfInvariantViolation);

        // No content change.
        let history = PolicyHistory {
            self_entries: vec![SelfModelEntry {
                state_record_id: PRIOR,
                field: FIELD.to_owned(),
                key: Some("honesty".to_owned()),
                value: serde_json::json!("still honest"),
                rollback: false,
            }],
            ..PolicyHistory::default()
        };
        let decision = decide(
            &proposal_with_candidate(candidate(serde_json::json!("still honest"), 1)),
            Some(history),
        );
        assert!(
            decision
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("no content change"))
        );

        // A subject on a self proposal.
        let mut p = proposal();
        p.subject_key = Some("user".to_owned());
        assert_eq!(
            decide(&p, Some(PolicyHistory::default())).reason_code,
            ReasonCode::SelfInvariantViolation
        );

        // An external origin.
        let mut p = proposal();
        p.origin_class = OriginClass::Reported;
        assert_eq!(
            decide(&p, Some(PolicyHistory::default())).reason_code,
            ReasonCode::SelfDomainContamination
        );

        // Content without the permanent internal label.
        let mut unlabeled =
            SelfModelCandidate::from_value(&candidate(serde_json::json!("still honest"), 1))
                .unwrap();
        unlabeled.internal_generated = false;
        let p = proposal_with_candidate(unlabeled.to_value().unwrap());
        assert_eq!(
            decide(&p, Some(PolicyHistory::default())).reason_code,
            ReasonCode::SelfInvariantViolation
        );

        // An unsupported operation.
        let mut p = proposal();
        p.operation = MutationOperation::Capture;
        assert_eq!(
            decide(&p, Some(PolicyHistory::default())).reason_code,
            ReasonCode::UnsupportedOperation
        );
    }

    #[test]
    fn external_evidence_cannot_support_a_self_change() {
        let mut p = proposal();
        let mut context = context_with(Some(PolicyHistory::default()));
        context.evidence = EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            REFLECTION,
            IndividualId::from_u128(1),
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
        )]);
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::SelfDomainContamination);

        // A Reflection observed rather than generated is still external.
        p.evidence_refs = vec![REFLECTION];
        let mut context = context_with(Some(PolicyHistory::default()));
        context.evidence = EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            REFLECTION,
            IndividualId::from_u128(1),
            EvidenceKind::Reflection,
            OriginClass::Observed,
        )]);
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::SelfDomainContamination);
    }

    #[test]
    fn identity_anchors_are_not_autonomously_rewritten() {
        let history = PolicyHistory {
            self_entries: vec![SelfModelEntry {
                state_record_id: PRIOR,
                field: "identity".to_owned(),
                key: Some("name".to_owned()),
                value: serde_json::json!("kamimusuhi"),
                rollback: false,
            }],
            ..PolicyHistory::default()
        };
        let mut p = proposal();
        let mut typed =
            SelfModelCandidate::from_value(&candidate(serde_json::json!("usurper"), 1)).unwrap();
        typed.field = "identity".to_owned();
        typed.key = Some("name".to_owned());
        p.candidate = typed.to_value().unwrap();
        let decision = decide(&p, Some(history));
        assert_eq!(decision.reason_code, ReasonCode::SelfInvariantViolation);
        assert!(
            decision
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("identity anchors"))
        );
    }

    #[test]
    fn a_rollback_is_exempt_from_the_rate_bound_and_must_name_its_record() {
        let now = UtcTimestamp::from_unix_millis(1_000);
        let applied = SelfMutationApplication {
            proposal_id: ProposalId::from_u128(200),
            state_record_id: PRIOR,
            field: FIELD.to_owned(),
            key: Some("honesty".to_owned()),
            magnitude: 1,
            applied_at: UtcTimestamp::from_unix_millis(now.unix_millis() - 1),
        };
        let history = PolicyHistory {
            self_entries: vec![SelfModelEntry {
                state_record_id: PRIOR,
                field: FIELD.to_owned(),
                key: Some("honesty".to_owned()),
                value: serde_json::json!("reinterpreted"),
                rollback: false,
            }],
            // The window is already exhausted; a rollback must still pass.
            self_applications: vec![applied.clone(), applied.clone(), applied.clone()],
            ..PolicyHistory::default()
        };

        let mut rollback =
            SelfModelCandidate::from_value(&candidate(serde_json::json!("still honest"), 1))
                .unwrap();
        rollback.rollback = true;
        rollback.restored_state_record_id = Some(PRIOR);
        let mut p = proposal();
        p.operation = MutationOperation::Correction;
        p.supersedes = Some(PRIOR);
        p.candidate = rollback.to_value().unwrap();
        let mut context = context_with(Some(history.clone()));
        context.supersedes_target = Some(crate::memory::StateRecordFacts {
            state_record_id: PRIOR,
            individual_id: IndividualId::from_u128(1),
            domain: MutationDomain::SelfModel,
            subject_key: None,
            lifecycle_state: crate::memory::LifecycleState::Active,
        });
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.disposition, Disposition::Accept, "{decision:?}");

        // A rollback that names a different record is refused.
        let other = MemoryId::from_u128(71);
        let mut wrong = p.clone();
        wrong.supersedes = Some(other);
        let mut typed = SelfModelCandidate::from_value(&wrong.candidate).unwrap();
        typed.restored_state_record_id = None;
        wrong.candidate = typed.to_value().unwrap();
        let mut context = context_with(Some(history));
        context.supersedes_target = Some(crate::memory::StateRecordFacts {
            state_record_id: other,
            individual_id: IndividualId::from_u128(1),
            domain: MutationDomain::SelfModel,
            subject_key: None,
            lifecycle_state: crate::memory::LifecycleState::Active,
        });
        let decision = SelfMutationPolicyV1::default()
            .decide(&wrong, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::SelfInvariantViolation);
    }

    #[test]
    fn non_self_non_dream_proposals_still_use_the_baseline_policy() {
        let mut p = proposal();
        p.domain = MutationDomain::Relationship;
        p.operation = MutationOperation::Fact;
        p.subject_key = Some("user".to_owned());
        p.origin_class = OriginClass::Reported;
        p.policy_version = MutationPolicyV0::VERSION;
        let mut context = context_with(Some(PolicyHistory::default()));
        context.evidence = EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            REFLECTION,
            IndividualId::from_u128(1),
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
        )]);
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.disposition, Disposition::Accept, "{decision:?}");
        assert_eq!(decision.policy_version, MutationPolicyV0::VERSION);
    }

    #[test]
    fn a_dream_memory_requires_the_label_and_two_sources() {
        let mut p = proposal();
        p.domain = MutationDomain::Episodic;
        p.operation = MutationOperation::Derive;
        p.subject_key = Some("user".to_owned());
        p.evidence_refs = Vec::new();
        p.candidate = serde_json::json!({
            "internal_generated": true,
            "origin_class": "dream",
            "via": "dream",
            "summary": "recombined",
        });
        p.derivation = Some(crate::belief::DerivationProvenance {
            rule: crate::belief::DerivationRule::Recombination,
            upstream_state_record_ids: vec![MemoryId::from_u128(1), MemoryId::from_u128(2)],
        });
        let mut context = context_with(Some(PolicyHistory::default()));
        context.upstream_targets = vec![
            upstream(1, MutationDomain::Episodic),
            upstream(2, MutationDomain::Episodic),
        ];
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.disposition, Disposition::Accept, "{decision:?}");

        // Without the label the proposal is not recognizably internal.
        p.candidate = serde_json::json!({"summary": "recombined"});
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::MalformedProposal);

        // A single-source "recombination" is not a recombination.
        p.candidate = serde_json::json!({
            "internal_generated": true, "origin_class": "dream", "via": "dream",
        });
        p.derivation = Some(crate::belief::DerivationProvenance {
            rule: crate::belief::DerivationRule::Recombination,
            upstream_state_record_ids: vec![MemoryId::from_u128(1)],
        });
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::SelfInvariantViolation);
    }

    fn upstream(id: u128, domain: MutationDomain) -> crate::memory::StateRecordFacts {
        crate::memory::StateRecordFacts {
            state_record_id: MemoryId::from_u128(id),
            individual_id: IndividualId::from_u128(1),
            domain,
            subject_key: Some("user".to_owned()),
            lifecycle_state: crate::memory::LifecycleState::Active,
        }
    }

    #[test]
    fn the_dream_memory_budget_rejects() {
        let mut p = proposal();
        p.domain = MutationDomain::Episodic;
        p.operation = MutationOperation::Derive;
        p.subject_key = Some("user".to_owned());
        p.evidence_refs = Vec::new();
        p.candidate = serde_json::json!({
            "internal_generated": true, "origin_class": "dream", "via": "dream",
        });
        p.derivation = Some(crate::belief::DerivationProvenance {
            rule: crate::belief::DerivationRule::Recombination,
            upstream_state_record_ids: vec![MemoryId::from_u128(1), MemoryId::from_u128(2)],
        });
        let mut context = context_with(Some(PolicyHistory {
            recent_dream_memories: SELF_MAX_DREAM_MEMORIES,
            ..PolicyHistory::default()
        }));
        context.upstream_targets = vec![
            upstream(1, MutationDomain::Episodic),
            upstream(2, MutationDomain::Episodic),
        ];
        let decision = SelfMutationPolicyV1::default()
            .decide(&p, &context)
            .unwrap();
        assert_eq!(decision.reason_code, ReasonCode::SelfRateLimited);
    }

    #[test]
    fn change_magnitude_is_deterministic_and_structural() {
        assert_eq!(change_magnitude(None, &serde_json::json!("x")), 1);
        assert_eq!(
            change_magnitude(
                Some(&serde_json::json!({"a": 1})),
                &serde_json::json!({"a": 1})
            ),
            0
        );
        assert_eq!(
            change_magnitude(
                Some(&serde_json::json!({"a": 1})),
                &serde_json::json!({"a": 2})
            ),
            1
        );
        assert_eq!(
            change_magnitude(
                Some(&serde_json::json!({"a": 1})),
                &serde_json::json!({"a": 1, "b": true})
            ),
            2
        );
        assert_eq!(
            change_magnitude(
                Some(&serde_json::json!(["a", "b"])),
                &serde_json::json!(["a", "c"])
            ),
            1
        );
        assert_eq!(
            change_magnitude(
                Some(&serde_json::json!({"a": 1})),
                &serde_json::json!(["a"])
            ),
            1
        );
    }
}

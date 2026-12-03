//! Dream pipeline and the reconsolidation axis (phase-3 W14).
//!
//! Sleep (W13) consolidates experience into beliefs. Dream goes one step
//! further: it *recombines* selected episodes into a hypothesis, then asks
//! whether that hypothesis is supported by current evidence and consistent
//! with what the individual already holds. Everything here is deterministic
//! code — no model call, no network, no randomness — so the same store state
//! dreams the same dream.
//!
//! Two hard rules shape the module:
//!
//! 1. **Dream content is permanently internal.** Every hypothesis carries
//!    [`OriginClass::Dream`] and an explicit internal-generation label. It can
//!    only leave this module as a *typed proposal* (a derived memory belief or
//!    a self revision) that must pass the mutation policy and the Continuity
//!    Kernel. Nothing here writes canonical state.
//! 2. **Reconsolidation is judged by prediction error, not similarity
//!    alone.** A new observation close to an existing episode is a *revision*
//!    only while the disagreement is moderate; a large contradiction is a new
//!    *differentiated* episode, and the original evidence is never overwritten
//!    (`docs/hourly-blindspot-surveys/2026-09-20-07-00-07.md`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ids::{EvidenceId, MemoryId};
use crate::mutation::OriginClass;

/// The wall-clock-independent record of where a dream came from. It is part of
/// the hypothesis payload so an activated dream belief always carries its
/// internal origin with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamProvenance {
    /// The episodic records that were recombined, in canonical order.
    pub source_state_record_ids: Vec<MemoryId>,
    /// The distinct root evidence behind those records.
    pub root_evidence_ids: Vec<EvidenceId>,
    /// Always "dream": the content was generated, not observed.
    pub lane: String,
    /// Digest of the deterministic recombination that produced the hypothesis.
    pub recombination_digest: String,
}

impl DreamProvenance {
    pub fn new(
        source_state_record_ids: Vec<MemoryId>,
        root_evidence_ids: Vec<EvidenceId>,
        recombination_digest: String,
    ) -> Self {
        Self {
            source_state_record_ids,
            root_evidence_ids,
            lane: "dream".to_owned(),
            recombination_digest,
        }
    }
}

/// A deterministic verification of one hypothesis against the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyVerdict {
    /// Current evidence supports the hypothesis and it does not contradict
    /// anything held.
    Supported,
    /// The hypothesis disagrees with current state by more than the
    /// contradiction threshold.
    Contradicted,
    /// Drawn from evidence that was corrected or deleted since selection.
    StaleSource,
    /// Nothing in the store can speak to it; a dream that asserts more than
    /// its sources is not automatically wrong, but it is not verifiable.
    Unverifiable,
}

/// Where a dream's output belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DreamRoute {
    /// A derived memory belief that recombines the sources.
    Memory,
    /// A revision of the individual's own self model.
    SelfModel,
    /// Nothing actionable; the dream is recorded but not proposed.
    NoOp,
}

/// What one dream produced. Counts and labels only: never record payload text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamHypothesis {
    /// Stable identity of the dream under one store state.
    pub id: String,
    pub provenance: DreamProvenance,
    /// The subject the recombination is about, when it has one.
    pub subject_key: Option<String>,
    /// Predicted next-observation token set, used as the "expected state".
    pub predicted: Vec<String>,
    /// The tokens the sources actually observed disagreeing with the
    /// prediction. This is the prediction-error surface.
    pub contradiction: Vec<String>,
    /// Deterministic magnitude of that disagreement.
    pub contradiction_magnitude: u32,
    pub reconsolidation: ReconsolidationDecision,
    pub verdict: ConsistencyVerdict,
    pub route: DreamRoute,
}

/// The reconsolidation axis: update an existing episode, or branch to a new
/// one? `similarity` alone would always say "update"; the prediction error is
/// what separates a light correction from a strong contradiction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconsolidationDecision {
    /// Low-to-moderate error: revise the existing episode's interpretation via
    /// a derived edge; the original evidence is untouched.
    Update,
    /// High error: keep the new observation as a differentiated episode.
    Differentiate,
    /// No usable overlap at all.
    Unrelated,
}

/// Thresholds for the reconsolidation axis. Pure constants of the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconsolidationPolicy {
    /// Below this error the new observation is treated as the same episode.
    pub update_below: u32,
    /// At or above this error the observation is differentiated.
    pub differentiate_at: u32,
    /// Minimum overlap (shared predicted tokens) for the two to be related.
    pub min_overlap: u32,
}

impl Default for ReconsolidationPolicy {
    fn default() -> Self {
        Self {
            update_below: 2,
            differentiate_at: 4,
            min_overlap: 1,
        }
    }
}

impl ReconsolidationPolicy {
    /// Decide how a new observation relates to an existing episode.
    ///
    /// `overlap` is the count of tokens they share, `error` the count of
    /// tokens that disagree. Both are computed structurally, never inferred
    /// from embedding distance.
    pub fn decide(&self, overlap: u32, error: u32) -> ReconsolidationDecision {
        if overlap < self.min_overlap {
            return ReconsolidationDecision::Unrelated;
        }
        if error >= self.differentiate_at {
            ReconsolidationDecision::Differentiate
        } else if error < self.update_below {
            ReconsolidationDecision::Update
        } else {
            // Between the two thresholds the stronger signal wins: a moderate
            // error that is at least the update bound leans to differentiation
            // because overwriting on weak evidence is the unsafe direction.
            ReconsolidationDecision::Differentiate
        }
    }

    /// Decision from the prediction sets themselves.
    pub fn decide_from_tokens(
        &self,
        predicted: &BTreeSet<String>,
        observed: &BTreeSet<String>,
    ) -> (ReconsolidationDecision, u32) {
        let overlap = predicted.intersection(observed).count() as u32;
        let error = observed.difference(predicted).count() as u32;
        (
            self.decide(
                overlap,
                error.max(predicted.difference(observed).count() as u32),
            ),
            error,
        )
    }
}

/// Structural tokenisation of a text value for deterministic comparison. It
/// is deliberately crude (lowercase words) because it must be reproducible,
/// not because it is a semantic model.
pub fn tokens(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

/// The permanent internal label every dream payload carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalGenerationLabel {
    pub internal_generated: bool,
    pub origin_class: OriginClass,
    pub lane: String,
}

impl Default for InternalGenerationLabel {
    fn default() -> Self {
        Self {
            internal_generated: true,
            origin_class: OriginClass::Dream,
            lane: "dream".to_owned(),
        }
    }
}

impl InternalGenerationLabel {
    /// The label as it is embedded in a candidate payload.
    pub fn as_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "internal_generated": self.internal_generated,
            "origin_class": self.origin_class,
            "via": self.lane,
        })
    }

    /// Whether an arbitrary payload still carries an honest label. A payload
    /// that dropped it is not dream content any more; the policy refuses it.
    pub fn is_intact(candidate: &serde_json::Value) -> bool {
        candidate
            .get("internal_generated")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            && candidate
                .get("origin_class")
                .and_then(serde_json::Value::as_str)
                == Some("dream")
            && candidate.get("via").and_then(serde_json::Value::as_str) == Some("dream")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reconsolidation_axis_uses_error_not_similarity_alone() {
        let policy = ReconsolidationPolicy::default();
        // Strong overlap but strong contradiction: differentiate, do not
        // overwrite.
        assert_eq!(
            policy.decide(5, policy.differentiate_at),
            ReconsolidationDecision::Differentiate
        );
        // Strong overlap, small disagreement: update in place.
        assert_eq!(policy.decide(5, 0), ReconsolidationDecision::Update);
        assert_eq!(policy.decide(5, 1), ReconsolidationDecision::Update);
        // No overlap is not a relation at all, however small the error.
        assert_eq!(policy.decide(0, 0), ReconsolidationDecision::Unrelated);
        // Same inputs always decide the same.
        assert_eq!(policy.decide(3, 2), policy.decide(3, 2));
    }

    #[test]
    fn token_decision_pairs_overlap_with_error() {
        let policy = ReconsolidationPolicy::default();
        let predicted = tokens("tea is warm and sweet");
        let observed = tokens("tea is warm and bitter");
        let (decision, error) = policy.decide_from_tokens(&predicted, &observed);
        assert_eq!(error, 1);
        assert_eq!(decision, ReconsolidationDecision::Update);

        let observed = tokens("rain fell quietly overnight");
        let (decision, _) = policy.decide_from_tokens(&predicted, &observed);
        assert_eq!(decision, ReconsolidationDecision::Unrelated);
    }

    #[test]
    fn the_internal_label_round_trips_and_detects_tampering() {
        let label = InternalGenerationLabel::default();
        assert!(InternalGenerationLabel::is_intact(&label.as_payload()));
        assert!(!InternalGenerationLabel::is_intact(
            &serde_json::json!({"internal_generated": true})
        ));
        assert!(!InternalGenerationLabel::is_intact(
            &serde_json::json!({"internal_generated": false, "origin_class": "dream", "via": "dream"})
        ));
    }
}

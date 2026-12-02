//! Bounded model-checking proof harnesses for [Kani](https://model-checking.github.io/kani/).
//!
//! Run with `cargo kani -p kamimusuhi-core` once `kani-verifier` is installed.
//! Each harness verifies an implicit invariant over symbolic inputs without
//! relying on random sampling.

use crate::bitemporal::ValidInterval;
use crate::c0::{
    GateDecision, ImprovementKind, ImprovementProposal, ProposalStatus, TurnMetrics,
    compare_replay, gate_decision,
};
use crate::cognitive_budget::{BudgetSignals, DeliberationTier, select_budget};
use crate::genome::{Genome, Phenotype};
use crate::heat_policy::{HEAT_MAX, live_heat, stability_seconds};
use crate::ids::{C0ProposalId, EvidenceId, IndividualId};
use crate::interoception::{InteroceptionSnapshot, ViabilityRegulator};
use crate::time::UtcTimestamp;

#[kani::proof]
fn proof_heat_policy_always_finite_and_bounded() {
    let use_count: u32 = kani::any();
    let mult: f64 = kani::any();
    let valence: f64 = kani::any();
    let s = stability_seconds(use_count, mult, valence);
    assert!(s.is_finite() && s >= 1.0);

    let base_heat: f64 = kani::any();
    let elapsed: f64 = kani::any();
    let h = live_heat(base_heat, elapsed, s);
    assert!(h.is_finite() && (0.0..=HEAT_MAX).contains(&h));
}

#[kani::proof]
fn proof_cognitive_budget_respects_privacy_and_headroom() {
    let headroom: f64 = kani::any();
    let signals = BudgetSignals {
        complexity: kani::any(),
        tool_needed: kani::any(),
        uncertainty: kani::any(),
        privacy_sensitive: true,
        compute_pressure: kani::any(),
        budget_headroom_usd: headroom,
    };
    let decision = select_budget(&signals);
    assert!(decision.budget.privacy_local_only);
    assert!(decision.tier <= DeliberationTier::Deliberate);
    assert!(decision.budget.max_cost_usd.is_finite());
    assert!(decision.budget.max_cost_usd >= 0.0);
    if headroom.is_finite() && headroom >= 0.0 {
        assert!(decision.budget.max_cost_usd <= headroom);
    }
}

#[kani::proof]
fn proof_bitemporal_inverted_interval_contains_nothing() {
    let from: i64 = kani::any();
    let to: i64 = kani::any();
    let probe: i64 = kani::any();
    kani::assume(from > to);
    let interval = ValidInterval::new(
        Some(UtcTimestamp::from_unix_millis(from)),
        Some(UtcTimestamp::from_unix_millis(to)),
    );
    assert!(interval.is_err());
    let _ = probe;
}

#[kani::proof]
#[kani::unwind(16)]
fn proof_c0_gate_rejects_nan_repetition_ratio() {
    let base_rep: f64 = kani::any();
    kani::assume(base_rep.is_finite() && (0.0..=1.0).contains(&base_rep));
    let baseline = [TurnMetrics {
        repetition_ratio: base_rep,
        retrieval_missed: false,
        unsupported_marker_count: 0,
        memories_surfaced: 1,
        response_chars: 100,
        length_deviation: None,
    }];
    let candidate = [TurnMetrics {
        repetition_ratio: f64::NAN,
        retrieval_missed: false,
        unsupported_marker_count: 0,
        memories_surfaced: 1,
        response_chars: 100,
        length_deviation: None,
    }];
    let report = compare_replay(&baseline, &candidate);
    let proposal = ImprovementProposal {
        proposal_id: C0ProposalId::from_u128(1),
        individual_id: IndividualId::from_u128(1),
        kind: ImprovementKind::RetrievalUpdate,
        target: "retrieval.history_messages".to_owned(),
        target_key: None,
        old_value: None,
        proposed_value: serde_json::Value::from(12),
        evidence_refs: vec![EvidenceId::from_u128(1)],
        expected_effect: None,
        risk: None,
        confidence: Some(0.8),
        status: ProposalStatus::Pending,
        rejection_reason: None,
        reflection_id: None,
        created_at: UtcTimestamp::from_unix_millis(0),
        decided_at: None,
        activation_seq: None,
    };
    let verdict = gate_decision(&proposal, &report);
    assert!(matches!(verdict, GateDecision::Reject { .. }));
}

#[kani::proof]
fn proof_phenotype_reflection_interval_never_truncates_down() {
    let turns: u32 = kani::any();
    kani::assume(turns > 0);
    let genome = Genome::with_id("kani");
    let mut phenotype = Phenotype::from_genome(&genome);
    phenotype.reflection_interval_scale = 1.5;
    let out = phenotype.reflection_interval(turns);
    assert!(out >= turns);
}

#[kani::proof]
#[kani::unwind(10)]
fn proof_interoception_sanitized_snapshot_always_valid() {
    let raw = InteroceptionSnapshot {
        compute_pressure: kani::any(),
        memory_integrity: kani::any(),
        prediction_error: kani::any(),
        novelty: kani::any(),
        unresolved_goal_pressure: kani::any(),
        consolidation_debt: kani::any(),
        budget_headroom: kani::any(),
        connectivity_health: kani::any(),
        privacy_risk: kani::any(),
    };
    let clean = raw.sanitized_copy();
    assert!(clean.is_valid());
    let report = ViabilityRegulator::evaluate(&clean);
    assert!(report.salience_threshold.is_finite());
    assert!((0.1..=0.95).contains(&report.salience_threshold));
}

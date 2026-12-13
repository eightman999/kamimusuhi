//! Bounded model-checking proof harnesses for [Kani](https://model-checking.github.io/kani/).
//!
//! Run with `cargo kani -p kamimusuhi-core` once `kani-verifier` is installed.
//! Each harness verifies an invariant over symbolic inputs without relying on
//! random sampling.
//!
//! Pin `kani-verifier` to 0.67.0. 0.68.0 panics in its own codegen
//! (`codegen_get_discriminant`, `TryFromIntError(PosOverflow)`) on `matches!`
//! over niche-optimised enums such as `Result<(), BeliefGraphError>`.
//! The belief-graph construction harnesses (`chain_*`, `remove_*`) build
//! multi-node graphs and currently exceed CBMC's practical budget on a laptop
//! (10+ minutes each); keep them for a CI job with a larger time budget.

use crate::belief::{BeliefGraph, BeliefGraphError, DerivationRule};
use crate::bitemporal::ValidInterval;
use crate::c0::{
    GateDecision, ImprovementKind, ImprovementProposal, MetricDelta, ProposalStatus, ReplayReport,
    axis_regressed, gate_decision,
};
use crate::cognitive_budget::{BudgetSignals, DeliberationTier, select_budget_core};
use crate::genome::Phenotype;
use crate::heat_policy::{HEAT_MAX, live_heat, stability_seconds};
use crate::ids::{C0ProposalId, EvidenceId, IndividualId, MemoryId};
use crate::interoception::{InteroceptionSnapshot, ViabilityRegulator};
use crate::time::UtcTimestamp;
use crate::verification_cascade::VerificationStage;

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
#[kani::unwind(8)]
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
    let (tier, budget, _reason) = select_budget_core(&signals);
    assert!(budget.privacy_local_only);
    assert!(tier <= DeliberationTier::Deliberate);
    assert!(budget.max_cost_usd.is_finite());
    assert!(budget.max_cost_usd >= 0.0);
    if headroom.is_finite() && headroom >= 0.0 {
        assert!(budget.max_cost_usd <= headroom);
    }
}

#[kani::proof]
fn proof_bitemporal_inverted_interval_contains_nothing() {
    let from: i64 = kani::any();
    let to: i64 = kani::any();
    kani::assume(from > to);
    let interval = ValidInterval::new(
        Some(UtcTimestamp::from_unix_millis(from)),
        Some(UtcTimestamp::from_unix_millis(to)),
    );
    assert!(interval.is_err());
}

#[kani::proof]
#[kani::unwind(4)]
fn proof_c0_gate_rejects_nan_repetition_ratio() {
    let base_rep: f64 = kani::any();
    let higher_is_better: bool = kani::any();
    assert!(axis_regressed(base_rep, f64::NAN, higher_is_better));
    assert!(axis_regressed(f64::NAN, base_rep, higher_is_better));
    assert!(axis_regressed(base_rep, f64::INFINITY, higher_is_better));

    let report = ReplayReport {
        turns: 1,
        all_completed: true,
        deltas: vec![MetricDelta {
            axis: String::new(),
            baseline: if base_rep.is_finite() { base_rep } else { 0.0 },
            candidate: f64::NAN,
            delta: f64::NAN,
        }],
        regressions: Vec::new(),
    };
    let proposal = ImprovementProposal {
        proposal_id: C0ProposalId::from_u128(1),
        individual_id: IndividualId::from_u128(1),
        kind: ImprovementKind::RetrievalUpdate,
        target: String::new(),
        target_key: None,
        old_value: None,
        proposed_value: serde_json::Value::Null,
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
    let phenotype = Phenotype {
        genome_id: String::new(),
        genome_hash: String::new(),
        exploration_probability: 0.35,
        recall_breadth_scale: 1.0,
        reflection_interval_scale: 1.5,
        change_acceptance: 0.5,
        retention_bias: 0.0,
        context_span_scale: 1.0,
    };
    let out = phenotype.reflection_interval(turns);
    assert!(out >= turns);
}

#[kani::proof]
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
}

#[kani::proof]
#[kani::unwind(16)]
fn proof_interoception_regulator_salience_always_bounded() {
    let unit = || (kani::any::<u8>() as f64) / 255.0;
    let clean = InteroceptionSnapshot {
        compute_pressure: unit(),
        memory_integrity: unit(),
        prediction_error: unit(),
        novelty: unit(),
        unresolved_goal_pressure: unit(),
        consolidation_debt: unit(),
        budget_headroom: unit(),
        connectivity_health: unit(),
        privacy_risk: unit(),
    };
    let report = ViabilityRegulator::evaluate(&clean);
    assert!(report.salience_threshold.is_finite());
    assert!((0.1..=0.95).contains(&report.salience_threshold));
}

#[kani::proof]
fn proof_verification_cascade_stage_ordering_is_strict() {
    let all = VerificationStage::ALL;
    let i: usize = kani::any();
    let j: usize = kani::any();
    kani::assume(i < all.len() && j < all.len());
    let wi = all[i].weight();
    assert!(wi.is_finite() && wi > 0.0 && wi <= 1.0);
    if i + 1 < all.len() {
        assert_eq!(all[i].next(), Some(all[i + 1]));
    } else {
        assert_eq!(all[i].next(), None);
    }
    if i < j {
        assert!(all[i].rank() < all[j].rank());
        assert!(all[i] < all[j]);
        assert!(all[i].weight() < all[j].weight());
    }
}

#[kani::proof]
fn proof_belief_graph_rejects_self_reference() {
    let id: u64 = kani::any();
    kani::assume(id != 0);
    let mut graph = BeliefGraph::new();
    let out = graph.insert_belief(
        MemoryId::from_u128(u128::from(id)),
        DerivationRule::Inference,
        vec![MemoryId::from_u128(u128::from(id))],
    );
    assert!(matches!(out, Err(BeliefGraphError::SelfReference(_))));
}

#[kani::proof]
fn proof_belief_graph_rejects_empty_upstream() {
    let id: u64 = kani::any();
    kani::assume(id != 0);
    let mut graph = BeliefGraph::new();
    let out = graph.insert_belief(
        MemoryId::from_u128(u128::from(id)),
        DerivationRule::Inference,
        Vec::new(),
    );
    assert!(matches!(out, Err(BeliefGraphError::EmptyUpstream)));
}

#[kani::proof]
#[kani::unwind(8)]
fn proof_belief_graph_chain_is_acyclic_and_closure_excludes_self() {
    let mut graph = BeliefGraph::new();
    graph.insert_claim(MemoryId::from_u128(1)).unwrap();
    graph
        .insert_belief(
            MemoryId::from_u128(2),
            DerivationRule::Inference,
            vec![MemoryId::from_u128(1)],
        )
        .unwrap();
    graph
        .insert_belief(
            MemoryId::from_u128(3),
            DerivationRule::Consolidation,
            vec![MemoryId::from_u128(2)],
        )
        .unwrap();
    assert!(graph.is_acyclic());
    assert_eq!(
        graph.downstream_closure(MemoryId::from_u128(1)),
        vec![MemoryId::from_u128(2), MemoryId::from_u128(3)]
    );
    for node in graph.node_ids() {
        let closure = graph.downstream_closure(node);
        assert!(!closure.contains(&node));
    }
}

#[kani::proof]
#[kani::unwind(8)]
fn proof_belief_graph_remove_returns_downstream_closure_and_stays_acyclic() {
    let mut graph = BeliefGraph::new();
    graph.insert_claim(MemoryId::from_u128(1)).unwrap();
    graph.insert_claim(MemoryId::from_u128(2)).unwrap();
    graph
        .insert_belief(
            MemoryId::from_u128(3),
            DerivationRule::Inference,
            vec![MemoryId::from_u128(1), MemoryId::from_u128(2)],
        )
        .unwrap();
    let removed = graph.remove(MemoryId::from_u128(1)).unwrap();
    assert_eq!(
        removed,
        vec![MemoryId::from_u128(1), MemoryId::from_u128(3)]
    );
    assert!(graph.is_acyclic());
    assert!(graph.get(MemoryId::from_u128(2)).is_some());
}

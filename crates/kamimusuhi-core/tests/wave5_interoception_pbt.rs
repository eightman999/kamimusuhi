//! Property checks for Wave 5 interoception and the reflex/salience gate.
//!
//! Failure persistence is disabled on every runner: a counterexample must
//! never leave a regression file behind in a working tree that only owns
//! these sources.

use kamimusuhi_core::interoception::{
    InteroceptionSnapshot, MaintenanceAction, PerceptionEvent, RegulationReason, RegulationReport,
    SALIENCE_THRESHOLD_MAX, SALIENCE_THRESHOLD_MIN, SalienceDecision, SalienceGate,
    SalienceOutcome, SalienceReason, ViabilityRegulator,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

fn runner() -> TestRunner {
    TestRunner::new(Config {
        failure_persistence: None,
        ..Config::default()
    })
}

/// Raw telemetry, including values no honest sensor should emit.
type RawSignals = (f64, f64, f64, f64, f64, f64, f64, f64, f64);

fn raw_signal() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(f64::NAN),
        Just(f64::INFINITY),
        Just(f64::NEG_INFINITY),
        Just(-0.0),
        Just(0.0),
        Just(1.0),
        (-2.0f64..3.0),
        any::<f64>(),
    ]
}

fn raw_signals() -> impl Strategy<Value = RawSignals> {
    (
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
        raw_signal(),
    )
}

fn raw_snapshot(
    (compute, integrity, error, novelty, goals, debt, headroom, health, risk): RawSignals,
) -> InteroceptionSnapshot {
    InteroceptionSnapshot {
        compute_pressure: compute,
        memory_integrity: integrity,
        prediction_error: error,
        novelty,
        unresolved_goal_pressure: goals,
        consolidation_debt: debt,
        budget_headroom: headroom,
        connectivity_health: health,
        privacy_risk: risk,
    }
}

fn signal_values(snapshot: &InteroceptionSnapshot) -> [f64; 9] {
    [
        snapshot.compute_pressure,
        snapshot.memory_integrity,
        snapshot.prediction_error,
        snapshot.novelty,
        snapshot.unresolved_goal_pressure,
        snapshot.consolidation_debt,
        snapshot.budget_headroom,
        snapshot.connectivity_health,
        snapshot.privacy_risk,
    ]
}

fn event_strategy() -> impl Strategy<Value = Vec<PerceptionEvent>> {
    vec((0u8..=10, any::<bool>(), 0u8..=3), 0..=24).prop_map(|items| {
        items
            .into_iter()
            .enumerate()
            .map(|(index, (score, urgent, summary))| {
                PerceptionEvent::new(
                    format!("e{index:03}"),
                    "sensor",
                    f64::from(score) / 10.0,
                    urgent,
                    format!("summary-{summary}"),
                )
            })
            .collect()
    })
}

fn explains(action: MaintenanceAction, report: &RegulationReport) -> bool {
    report.reasons.iter().any(|reason| {
        matches!(
            (action, reason),
            (
                MaintenanceAction::ScheduleConsolidation,
                RegulationReason::ConsolidationDebtHigh { .. }
                    | RegulationReason::MemoryIntegrityLow { .. },
            ) | (
                MaintenanceAction::DeferNonEssentialWork,
                RegulationReason::ComputePressureHigh { .. }
                    | RegulationReason::BudgetHeadroomLow { .. },
            ) | (
                MaintenanceAction::ReduceWorkspaceLoad,
                RegulationReason::ComputePressureHigh { .. }
                    | RegulationReason::BudgetHeadroomLow { .. },
            ) | (
                MaintenanceAction::EnterRestCycle,
                RegulationReason::SleepPressureHigh
            ) | (
                MaintenanceAction::VerifyConnectivity,
                RegulationReason::ConnectivityHealthLow { .. },
            ) | (
                MaintenanceAction::TightenPrivacyBoundary,
                RegulationReason::PrivacyRiskHigh { .. },
            )
        )
    })
}

fn expected_promotions(events: &[PerceptionEvent], threshold: f64, budget: usize) -> Vec<String> {
    let threshold = threshold.clamp(SALIENCE_THRESHOLD_MIN, SALIENCE_THRESHOLD_MAX);
    let mut candidates: Vec<&PerceptionEvent> = events
        .iter()
        .filter(|event| !event.is_urgent_reflex && event.salience >= threshold)
        .collect();
    candidates.sort_by(|a, b| {
        b.salience
            .total_cmp(&a.salience)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    candidates
        .into_iter()
        .take(budget)
        .map(|event| event.event_id.clone())
        .collect()
}

#[test]
fn sanitization_always_produces_a_valid_unit_interval() {
    runner()
        .run(&raw_signals(), |raw| {
            let snapshot = raw_snapshot(raw).sanitized_copy();
            prop_assert!(snapshot.is_valid());
            prop_assert_eq!(snapshot.validate(), Ok(()));
            for value in signal_values(&snapshot) {
                prop_assert!(value.is_finite());
                prop_assert!((0.0..=1.0).contains(&value));
            }
            Ok(())
        })
        .expect("sanitization must always yield bounded state");
}

#[test]
fn non_finite_inputs_take_the_conservative_fail_safe() {
    runner()
        .run(&Just(()), |_| {
            let sanitized = InteroceptionSnapshot::sanitized(
                f64::NAN,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NAN,
                f64::INFINITY,
                f64::NAN,
                f64::NEG_INFINITY,
                f64::INFINITY,
            );
            prop_assert_eq!(sanitized.compute_pressure, 1.0);
            prop_assert_eq!(sanitized.memory_integrity, 0.0);
            prop_assert_eq!(sanitized.prediction_error, 1.0);
            prop_assert_eq!(sanitized.novelty, 0.0);
            prop_assert_eq!(sanitized.unresolved_goal_pressure, 0.0);
            prop_assert_eq!(sanitized.consolidation_debt, 1.0);
            prop_assert_eq!(sanitized.budget_headroom, 0.0);
            prop_assert_eq!(sanitized.connectivity_health, 0.0);
            prop_assert_eq!(sanitized.privacy_risk, 1.0);
            prop_assert!(sanitized.is_valid());
            Ok(())
        })
        .expect("NaN and infinity must never become optimistic readings");
}

#[test]
fn regulation_is_deterministic_bounded_and_explained() {
    runner()
        .run(&raw_signals(), |raw| {
            let snapshot = raw_snapshot(raw);
            let first = ViabilityRegulator::evaluate(&snapshot);
            let second = ViabilityRegulator::evaluate(&snapshot);
            prop_assert_eq!(&first, &second);
            prop_assert!(
                (SALIENCE_THRESHOLD_MIN..=SALIENCE_THRESHOLD_MAX)
                    .contains(&first.salience_threshold)
            );
            if first.sleep_pressure_high {
                prop_assert!(first.reasons.contains(&RegulationReason::SleepPressureHigh));
            }
            if first.degrade_to_reflex {
                prop_assert!(
                    first
                        .reasons
                        .contains(&RegulationReason::ReflexDegradationRequired)
                );
            }
            for action in &first.maintenance_actions {
                prop_assert!(explains(*action, &first));
            }
            Ok(())
        })
        .expect("regulation must be pure, bounded and auditable");
}

#[test]
fn extreme_pressure_or_low_headroom_forces_reflex_degradation() {
    let strategy = (0.90f64..=1.0, 0.0f64..=0.2, raw_signals(), any::<bool>());
    runner()
        .run(&strategy, |(pressure, headroom, other, use_pressure)| {
            let (compute_pressure, budget_headroom) = if use_pressure {
                (pressure, 0.5)
            } else {
                (0.1, headroom)
            };
            let (_, integrity, error, novelty, goals, debt, _, health, risk) = other;
            let snapshot = InteroceptionSnapshot::sanitized(
                compute_pressure,
                integrity,
                error,
                novelty,
                goals,
                debt,
                budget_headroom,
                health,
                risk,
            );
            let report = ViabilityRegulator::evaluate(&snapshot);
            prop_assert!(report.degrade_to_reflex);
            prop_assert!(
                report
                    .reasons
                    .contains(&RegulationReason::ReflexDegradationRequired)
            );
            Ok(())
        })
        .expect("scarcity must degrade to the reflex path");
}

#[test]
fn gate_ranking_is_deterministic_and_ties_break_on_event_id() {
    let strategy = (event_strategy(), -0.5f64..1.5, 0usize..=24);
    runner()
        .run(&strategy, |(events, threshold, budget)| {
            let first = SalienceGate::filter_and_promote(&events, threshold, budget);
            let second = SalienceGate::filter_and_promote(&events, threshold, budget);
            prop_assert_eq!(&first, &second);

            let expected = expected_promotions(&events, threshold, budget);
            let actual: Vec<&str> = first
                .promoted
                .iter()
                .map(|event| event.event_id.as_str())
                .collect();
            prop_assert_eq!(actual, expected);
            Ok(())
        })
        .expect("promotion order must be a pure function of salience and ID");
}

#[test]
fn gate_respects_a_strict_workspace_budget() {
    let strategy = (event_strategy(), 0usize..=12);
    runner()
        .run(&strategy, |(events, budget)| {
            let decision: SalienceDecision =
                SalienceGate::filter_and_promote(&events, 0.25, budget);
            prop_assert!(decision.promoted.len() <= budget);
            prop_assert_eq!(decision.audit.len(), events.len());
            prop_assert_eq!(
                decision.promoted.len() + decision.discarded.len() + decision.reflex_handled.len(),
                events.len()
            );
            Ok(())
        })
        .expect("workspace promotion must never exceed its budget");
}

#[test]
fn reflex_events_bypass_the_threshold_and_never_mutate_canonical_state() {
    let strategy = (event_strategy(), -1.0f64..2.0, 0usize..=8);
    runner()
        .run(&strategy, |(events, threshold, budget)| {
            let decision = SalienceGate::filter_and_promote(&events, threshold, budget);
            let urgent: Vec<&str> = events
                .iter()
                .filter(|event| event.is_urgent_reflex)
                .map(|event| event.event_id.as_str())
                .collect();
            let mut handled: Vec<&str> = decision
                .reflex_handled
                .iter()
                .map(|event| event.event_id.as_str())
                .collect();
            handled.sort_unstable();
            let mut urgent_sorted = urgent.clone();
            urgent_sorted.sort_unstable();
            prop_assert_eq!(handled, urgent_sorted);
            for event in decision.promoted.iter().chain(decision.discarded.iter()) {
                prop_assert!(!event.is_urgent_reflex);
                prop_assert!(!event.can_mutate_canonical_state());
            }
            for entry in &decision.audit {
                prop_assert!(!entry.can_mutate_canonical_state);
            }
            prop_assert!(!decision.can_mutate_canonical_state);
            Ok(())
        })
        .expect("urgent perception must stay on the read-only reflex path");
}

#[test]
fn audit_reason_matches_the_outcome() {
    let strategy = (event_strategy(), 0usize..=12);
    runner()
        .run(&strategy, |(events, budget)| {
            let decision = SalienceGate::filter_and_promote(&events, 0.5, budget);
            let mut ids: Vec<&str> = decision
                .audit
                .iter()
                .map(|entry| entry.event_id.as_str())
                .collect();
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            prop_assert_eq!(&ids, &sorted);
            ids.dedup();
            prop_assert_eq!(ids.len(), events.len());
            for entry in &decision.audit {
                match entry.reason {
                    SalienceReason::UrgentReflexFastPath => {
                        prop_assert_eq!(entry.outcome, SalienceOutcome::ReflexFastPath);
                    }
                    SalienceReason::SalienceAtOrAboveThreshold => {
                        prop_assert!(
                            decision
                                .promoted
                                .iter()
                                .any(|event| event.event_id == entry.event_id)
                        );
                    }
                    SalienceReason::BelowSalienceThreshold
                    | SalienceReason::WorkspaceBudgetExhausted => {
                        prop_assert!(
                            decision
                                .discarded
                                .iter()
                                .any(|event| event.event_id == entry.event_id)
                        );
                    }
                }
                prop_assert!(entry.salience.is_finite());
                prop_assert!((0.0..=1.0).contains(&entry.salience));
            }
            Ok(())
        })
        .expect("every input event needs an explicit promote/discard reason");
}

#[test]
fn serde_round_trip_preserves_the_bounded_snapshot() {
    runner()
        .run(&raw_signals(), |raw| {
            let snapshot = raw_snapshot(raw).sanitized_copy();
            let json = serde_json::to_string(&snapshot).expect("sanitized state serializes");
            let restored: InteroceptionSnapshot =
                serde_json::from_str(&json).expect("bounded state deserializes");
            // serde_json's decimal formatting is not bit-exact for every f64;
            // what must survive is a bounded, practically identical reading.
            for (left, right) in signal_values(&restored)
                .into_iter()
                .zip(signal_values(&snapshot))
            {
                prop_assert!((left - right).abs() <= 1e-12);
            }
            prop_assert!(restored.is_valid());
            Ok(())
        })
        .expect("serialized interoception state must remain bounded");
}

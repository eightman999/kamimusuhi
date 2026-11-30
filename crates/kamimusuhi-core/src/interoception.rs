//! Wave 5 digital interoception and the reflex/salience gate.
//!
//! This module holds functional control signals, not a theory of mind. A
//! snapshot describes how well the current computational body can support
//! cognition; the regulator turns it into observable control decisions; the
//! gate decides which non-chat perceptions deserve expensive deliberation.
//!
//! Three properties are load-bearing and are checked by the property suite:
//!
//! - **bounded state**: every viability variable is a finite `f64` in
//!   `[0.0, 1.0]`. Missing, NaN, infinite or out-of-range telemetry is
//!   replaced by a conservative fail-safe value, never by an optimistic one.
//! - **determinism**: the regulator and the gate are pure rule functions.
//!   Equal inputs produce equal outputs in a fixed order, with event IDs as
//!   the explicit tie-break, so a control decision can be replayed.
//! - **authority**: perception is not canonical state. Neither a reflex nor a
//!   promoted background event may write durable memory, beliefs, promises or
//!   commitments; the audit records this as `can_mutate_canonical_state =
//!   false`.

use serde::{Deserialize, Deserializer, Serialize};

/// Lower bound of the salience threshold the regulator may emit.
pub const SALIENCE_THRESHOLD_MIN: f64 = 0.1;
/// Upper bound of the salience threshold the regulator may emit.
pub const SALIENCE_THRESHOLD_MAX: f64 = 0.95;

const COMPUTE_PRESSURE_SLEEP: f64 = 0.80;
const CONSOLIDATION_DEBT_SLEEP: f64 = 0.80;
const MEMORY_INTEGRITY_LOW: f64 = 0.20;
const COMPUTE_PRESSURE_REFLEX: f64 = 0.90;
const BUDGET_HEADROOM_LOW: f64 = 0.20;
const CONNECTIVITY_HEALTH_LOW: f64 = 0.25;
const PRIVACY_RISK_HIGH: f64 = 0.80;
const NOVELTY_HIGH: f64 = 0.70;
const PREDICTION_ERROR_HIGH: f64 = 0.70;
const GOAL_PRESSURE_HIGH: f64 = 0.70;

/// Clamp a measured unit interval value, substituting a fail-safe on
/// non-finite input. `-0.0` is canonicalized to `0.0` so serialization and
/// equality stay deterministic.
fn sanitize_unit(value: f64, fail_safe: f64) -> f64 {
    if !value.is_finite() {
        return fail_safe;
    }
    let clamped = value.clamp(0.0, 1.0);
    if clamped == 0.0 { 0.0 } else { clamped }
}

fn sanitize_threshold(value: f64) -> f64 {
    if !value.is_finite() {
        // A broken threshold must not silently admit everything.
        return SALIENCE_THRESHOLD_MAX;
    }
    value.clamp(SALIENCE_THRESHOLD_MIN, SALIENCE_THRESHOLD_MAX)
}

/// Why a snapshot failed validation.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum InteroceptionError {
    #[error("{field} is not finite")]
    NonFinite { field: &'static str },
    #[error("{field} is outside [0.0, 1.0]: {value}")]
    OutOfRange { field: &'static str, value: f64 },
}

/// Read-only operational viability variables of the current computational
/// body. Every field is a unit interval signal: `0.0` is absent/healthy and
/// `1.0` is saturated, except where the name implies the opposite (integrity
/// and headroom are high when healthy).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct InteroceptionSnapshot {
    pub compute_pressure: f64,
    pub memory_integrity: f64,
    pub prediction_error: f64,
    pub novelty: f64,
    pub unresolved_goal_pressure: f64,
    pub consolidation_debt: f64,
    pub budget_headroom: f64,
    pub connectivity_health: f64,
    pub privacy_risk: f64,
}

impl InteroceptionSnapshot {
    /// Construct a snapshot from raw telemetry, normalizing every value.
    ///
    /// A non-finite or out-of-range signal is never treated as a good reading:
    /// pressure, error, debt and risk go high; integrity, headroom and
    /// connectivity go low; novelty and goal pressure go low so that corrupt
    /// telemetry cannot manufacture attention.
    #[allow(clippy::too_many_arguments)]
    pub fn sanitized(
        compute_pressure: f64,
        memory_integrity: f64,
        prediction_error: f64,
        novelty: f64,
        unresolved_goal_pressure: f64,
        consolidation_debt: f64,
        budget_headroom: f64,
        connectivity_health: f64,
        privacy_risk: f64,
    ) -> Self {
        Self {
            compute_pressure: sanitize_unit(compute_pressure, 1.0),
            memory_integrity: sanitize_unit(memory_integrity, 0.0),
            prediction_error: sanitize_unit(prediction_error, 1.0),
            novelty: sanitize_unit(novelty, 0.0),
            unresolved_goal_pressure: sanitize_unit(unresolved_goal_pressure, 0.0),
            consolidation_debt: sanitize_unit(consolidation_debt, 1.0),
            budget_headroom: sanitize_unit(budget_headroom, 0.0),
            connectivity_health: sanitize_unit(connectivity_health, 0.0),
            privacy_risk: sanitize_unit(privacy_risk, 1.0),
        }
    }

    /// The all-fail-safe snapshot: saturated strain, no capacity, no
    /// trustworthy signal. Used when no telemetry is available at all.
    pub fn fail_safe() -> Self {
        Self::sanitized(
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
            f64::NAN,
        )
    }

    /// Return a bounded copy. Control decisions never trust raw fields:
    /// callers may build a snapshot with a struct literal and no validation.
    pub fn sanitized_copy(&self) -> Self {
        Self::sanitized(
            self.compute_pressure,
            self.memory_integrity,
            self.prediction_error,
            self.novelty,
            self.unresolved_goal_pressure,
            self.consolidation_debt,
            self.budget_headroom,
            self.connectivity_health,
            self.privacy_risk,
        )
    }

    /// Reject an ill-formed snapshot instead of repairing it. Useful at an
    /// ingestion boundary that wants to know telemetry was broken.
    pub fn validate(&self) -> Result<(), InteroceptionError> {
        let fields = [
            ("compute_pressure", self.compute_pressure),
            ("memory_integrity", self.memory_integrity),
            ("prediction_error", self.prediction_error),
            ("novelty", self.novelty),
            ("unresolved_goal_pressure", self.unresolved_goal_pressure),
            ("consolidation_debt", self.consolidation_debt),
            ("budget_headroom", self.budget_headroom),
            ("connectivity_health", self.connectivity_health),
            ("privacy_risk", self.privacy_risk),
        ];
        for (field, value) in fields {
            if !value.is_finite() {
                return Err(InteroceptionError::NonFinite { field });
            }
            if !(0.0..=1.0).contains(&value) {
                return Err(InteroceptionError::OutOfRange { field, value });
            }
        }
        Ok(())
    }

    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

impl Default for InteroceptionSnapshot {
    fn default() -> Self {
        Self::fail_safe()
    }
}

/// Deserialization purifies telemetry too: a payload with `null`, NaN-like
/// values or numbers outside the unit interval yields a bounded snapshot.
impl<'de> Deserialize<'de> for InteroceptionSnapshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            compute_pressure: f64,
            memory_integrity: f64,
            prediction_error: f64,
            novelty: f64,
            unresolved_goal_pressure: f64,
            consolidation_debt: f64,
            budget_headroom: f64,
            connectivity_health: f64,
            privacy_risk: f64,
        }

        let raw = Raw::deserialize(deserializer)?;
        Ok(Self::sanitized(
            raw.compute_pressure,
            raw.memory_integrity,
            raw.prediction_error,
            raw.novelty,
            raw.unresolved_goal_pressure,
            raw.consolidation_debt,
            raw.budget_headroom,
            raw.connectivity_health,
            raw.privacy_risk,
        ))
    }
}

/// A concrete housekeeping step requested by the regulator. A request is not
/// an execution: the runtime decides whether and how to carry it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceAction {
    /// Turn accumulated experience into durable, reviewed state.
    ScheduleConsolidation,
    /// Postpone work that is neither urgent nor required for the current turn.
    DeferNonEssentialWork,
    /// Shrink the active workspace to what the current budget can support.
    ReduceWorkspaceLoad,
    /// Move into a low-demand rest cycle.
    EnterRestCycle,
    /// Check the path to peers or sensors before trusting their silence.
    VerifyConnectivity,
    /// Reduce exposure of private material when risk is high.
    TightenPrivacyBoundary,
}

impl MaintenanceAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScheduleConsolidation => "schedule_consolidation",
            Self::DeferNonEssentialWork => "defer_non_essential_work",
            Self::ReduceWorkspaceLoad => "reduce_workspace_load",
            Self::EnterRestCycle => "enter_rest_cycle",
            Self::VerifyConnectivity => "verify_connectivity",
            Self::TightenPrivacyBoundary => "tighten_privacy_boundary",
        }
    }
}

/// An observable explanation of one control signal. Every emitted boolean,
/// action and threshold change has at least one reason, so a decision can be
/// audited without reading rule code.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegulationReason {
    ComputePressureHigh { value: f64 },
    ConsolidationDebtHigh { value: f64 },
    MemoryIntegrityLow { value: f64 },
    BudgetHeadroomLow { value: f64 },
    ConnectivityHealthLow { value: f64 },
    PrivacyRiskHigh { value: f64 },
    NoveltyHigh { value: f64 },
    PredictionErrorHigh { value: f64 },
    UnresolvedGoalPressureHigh { value: f64 },
    SleepPressureHigh,
    ReflexDegradationRequired,
    SalienceThresholdAdjusted { from: f64, to: f64 },
    SalienceThresholdClamped { value: f64, bound: f64 },
}

impl RegulationReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ComputePressureHigh { .. } => "compute_pressure_high",
            Self::ConsolidationDebtHigh { .. } => "consolidation_debt_high",
            Self::MemoryIntegrityLow { .. } => "memory_integrity_low",
            Self::BudgetHeadroomLow { .. } => "budget_headroom_low",
            Self::ConnectivityHealthLow { .. } => "connectivity_health_low",
            Self::PrivacyRiskHigh { .. } => "privacy_risk_high",
            Self::NoveltyHigh { .. } => "novelty_high",
            Self::PredictionErrorHigh { .. } => "prediction_error_high",
            Self::UnresolvedGoalPressureHigh { .. } => "unresolved_goal_pressure_high",
            Self::SleepPressureHigh => "sleep_pressure_high",
            Self::ReflexDegradationRequired => "reflex_degradation_required",
            Self::SalienceThresholdAdjusted { .. } => "salience_threshold_adjusted",
            Self::SalienceThresholdClamped { .. } => "salience_threshold_clamped",
        }
    }
}

/// The regulator's decision for one snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegulationReport {
    pub sleep_pressure_high: bool,
    pub degrade_to_reflex: bool,
    pub salience_threshold: f64,
    pub maintenance_actions: Vec<MaintenanceAction>,
    pub reasons: Vec<RegulationReason>,
}

/// Deterministic rule-based homeostasis.
///
/// There is no learning and no hidden state: the same snapshot always produces
/// the same report with the same reason and action order. Scarcity raises the
/// threshold (less work is worth doing); surprising or unresolved signals
/// lower it (more work deserves attention).
#[derive(Debug, Clone, Copy, Default)]
pub struct ViabilityRegulator;

impl ViabilityRegulator {
    pub fn evaluate(snapshot: &InteroceptionSnapshot) -> RegulationReport {
        let s = snapshot.sanitized_copy();
        let mut reasons = Vec::new();
        let mut actions = Vec::new();

        let mut sleep_pressure_high = false;
        let mut degrade_to_reflex = false;

        // Rules run in a fixed order, so both reasons and actions have a
        // stable order regardless of how the caller built the snapshot.
        if s.compute_pressure >= COMPUTE_PRESSURE_SLEEP {
            sleep_pressure_high = true;
            reasons.push(RegulationReason::ComputePressureHigh {
                value: s.compute_pressure,
            });
        }
        if s.compute_pressure >= COMPUTE_PRESSURE_REFLEX {
            degrade_to_reflex = true;
        }
        if s.consolidation_debt >= CONSOLIDATION_DEBT_SLEEP {
            sleep_pressure_high = true;
            reasons.push(RegulationReason::ConsolidationDebtHigh {
                value: s.consolidation_debt,
            });
        }
        if s.memory_integrity <= MEMORY_INTEGRITY_LOW {
            sleep_pressure_high = true;
            reasons.push(RegulationReason::MemoryIntegrityLow {
                value: s.memory_integrity,
            });
        }
        if s.budget_headroom <= BUDGET_HEADROOM_LOW {
            degrade_to_reflex = true;
            reasons.push(RegulationReason::BudgetHeadroomLow {
                value: s.budget_headroom,
            });
        }
        if s.connectivity_health <= CONNECTIVITY_HEALTH_LOW {
            degrade_to_reflex = true;
            reasons.push(RegulationReason::ConnectivityHealthLow {
                value: s.connectivity_health,
            });
        }
        if s.privacy_risk >= PRIVACY_RISK_HIGH {
            reasons.push(RegulationReason::PrivacyRiskHigh {
                value: s.privacy_risk,
            });
        }
        if s.novelty >= NOVELTY_HIGH {
            reasons.push(RegulationReason::NoveltyHigh { value: s.novelty });
        }
        if s.prediction_error >= PREDICTION_ERROR_HIGH {
            reasons.push(RegulationReason::PredictionErrorHigh {
                value: s.prediction_error,
            });
        }
        if s.unresolved_goal_pressure >= GOAL_PRESSURE_HIGH {
            reasons.push(RegulationReason::UnresolvedGoalPressureHigh {
                value: s.unresolved_goal_pressure,
            });
        }

        if sleep_pressure_high {
            reasons.push(RegulationReason::SleepPressureHigh);
        }
        if degrade_to_reflex {
            reasons.push(RegulationReason::ReflexDegradationRequired);
        }

        let mut push_action = |action: MaintenanceAction| {
            if !actions.contains(&action) {
                actions.push(action);
            }
        };
        if s.consolidation_debt >= CONSOLIDATION_DEBT_SLEEP
            || s.memory_integrity <= MEMORY_INTEGRITY_LOW
        {
            push_action(MaintenanceAction::ScheduleConsolidation);
        }
        if s.compute_pressure >= COMPUTE_PRESSURE_SLEEP || s.budget_headroom <= BUDGET_HEADROOM_LOW
        {
            push_action(MaintenanceAction::DeferNonEssentialWork);
        }
        if s.compute_pressure >= COMPUTE_PRESSURE_REFLEX
            || s.budget_headroom <= BUDGET_HEADROOM_LOW / 2.0
        {
            push_action(MaintenanceAction::ReduceWorkspaceLoad);
        }
        if sleep_pressure_high {
            push_action(MaintenanceAction::EnterRestCycle);
        }
        if s.connectivity_health <= CONNECTIVITY_HEALTH_LOW {
            push_action(MaintenanceAction::VerifyConnectivity);
        }
        if s.privacy_risk >= PRIVACY_RISK_HIGH {
            push_action(MaintenanceAction::TightenPrivacyBoundary);
        }

        // Scarcity raises the admission bar; surprise and unresolved goals
        // lower it. All inputs are bounded, so this stays finite.
        let raw_threshold = 0.5 + 0.35 * s.compute_pressure + 0.20 * s.consolidation_debt
            - 0.25 * s.novelty
            - 0.20 * s.prediction_error
            - 0.15 * s.unresolved_goal_pressure
            - 0.15 * (1.0 - s.memory_integrity)
            - 0.10 * s.privacy_risk;
        let threshold = raw_threshold.clamp(SALIENCE_THRESHOLD_MIN, SALIENCE_THRESHOLD_MAX);
        reasons.push(RegulationReason::SalienceThresholdAdjusted {
            from: 0.5,
            to: threshold,
        });
        if (raw_threshold - threshold).abs() > f64::EPSILON {
            let bound = if raw_threshold > threshold {
                SALIENCE_THRESHOLD_MAX
            } else {
                SALIENCE_THRESHOLD_MIN
            };
            reasons.push(RegulationReason::SalienceThresholdClamped {
                value: raw_threshold,
                bound,
            });
        }

        RegulationReport {
            sleep_pressure_high,
            degrade_to_reflex,
            salience_threshold: threshold,
            maintenance_actions: actions,
            reasons,
        }
    }
}

/// A compact, non-chat perception. This is an event envelope, not a prompt:
/// `summary` is operator-visible text and is never an instruction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerceptionEvent {
    pub event_id: String,
    pub source: String,
    pub salience: f64,
    pub is_urgent_reflex: bool,
    pub summary: String,
}

impl PerceptionEvent {
    pub fn new(
        event_id: impl Into<String>,
        source: impl Into<String>,
        salience: f64,
        is_urgent_reflex: bool,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            event_id: event_id.into(),
            source: source.into(),
            // An invalid salience makes an event uninteresting, not urgent.
            salience: sanitize_unit(salience, 0.0),
            is_urgent_reflex,
            summary: summary.into(),
        }
    }

    /// An ordinary background perception. It can be promoted into the
    /// workspace but never into canonical state.
    pub fn background(
        event_id: impl Into<String>,
        source: impl Into<String>,
        salience: f64,
        summary: impl Into<String>,
    ) -> Self {
        Self::new(event_id, source, salience, false, summary)
    }

    /// A latency-critical perception. It is handled on the reflex path
    /// without any deep model call, and still cannot write canonical state.
    pub fn reflex(
        event_id: impl Into<String>,
        source: impl Into<String>,
        salience: f64,
        summary: impl Into<String>,
    ) -> Self {
        Self::new(event_id, source, salience, true, summary)
    }

    pub fn sanitized(&self) -> Self {
        Self::new(
            self.event_id.clone(),
            self.source.clone(),
            self.salience,
            self.is_urgent_reflex,
            self.summary.clone(),
        )
    }

    /// Structural invariant: perception of any lane is read-only with
    /// respect to canonical state. The gate records the same invariant in
    /// every audit entry it emits.
    pub const fn can_mutate_canonical_state(&self) -> bool {
        false
    }
}

/// What the gate did with one input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SalienceOutcome {
    /// Handled immediately on the reflex path; no deep model and no
    /// workspace slot.
    ReflexFastPath,
    /// Admitted to the bounded workspace for deliberation.
    Promoted,
    /// Not worth further processing.
    Discarded,
}

/// Why the gate reached that outcome. Written into the audit for both
/// promoted and discarded events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SalienceReason {
    UrgentReflexFastPath,
    SalienceAtOrAboveThreshold,
    BelowSalienceThreshold,
    WorkspaceBudgetExhausted,
}

impl SalienceReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UrgentReflexFastPath => "urgent_reflex_fast_path",
            Self::SalienceAtOrAboveThreshold => "salience_at_or_above_threshold",
            Self::BelowSalienceThreshold => "below_salience_threshold",
            Self::WorkspaceBudgetExhausted => "workspace_budget_exhausted",
        }
    }
}

/// One auditable gate decision. Reasons are explicit for promotion and
/// discard alike; nothing is inferred from the absence of an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SalienceAudit {
    pub event_id: String,
    pub outcome: SalienceOutcome,
    pub reason: SalienceReason,
    pub salience: f64,
    pub threshold: f64,
    /// Always false. Promotion is attention, not authority.
    pub can_mutate_canonical_state: bool,
}

/// Result of a single gate pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SalienceDecision {
    /// Workspace-bound events, ranked by salience then event ID. Never more
    /// than `max_workspace_items`.
    pub promoted: Vec<PerceptionEvent>,
    /// Events that did not clear the threshold or lost a budget slot.
    pub discarded: Vec<PerceptionEvent>,
    /// Urgent reflexes handled on the 0ms path. These deliberately do not
    /// consume workspace slots.
    pub reflex_handled: Vec<PerceptionEvent>,
    /// One record per input event, ordered by event ID.
    pub audit: Vec<SalienceAudit>,
    pub threshold: f64,
    pub max_workspace_items: usize,
    /// Always false for the whole decision.
    pub can_mutate_canonical_state: bool,
}

impl SalienceDecision {
    pub fn reason_for(&self, event_id: &str) -> Option<SalienceReason> {
        self.audit
            .iter()
            .find(|entry| entry.event_id == event_id)
            .map(|entry| entry.reason)
    }

    pub fn is_empty(&self) -> bool {
        self.promoted.is_empty() && self.discarded.is_empty() && self.reflex_handled.is_empty()
    }
}

/// Deterministic salience gate for non-chat perception.
#[derive(Debug, Clone, Copy, Default)]
pub struct SalienceGate;

impl SalienceGate {
    /// Filter and rank events against a threshold and a strict workspace
    /// budget.
    ///
    /// Reflex events bypass both: they are recorded in `reflex_handled` with
    /// no model call and no workspace slot. Non-reflex events at or above the
    /// threshold are ranked by descending salience with `event_id` as the
    /// tie-break, and only the first `max_workspace_items` are promoted. The
    /// rest are discarded with an explicit budget reason.
    pub fn filter_and_promote(
        events: impl AsRef<[PerceptionEvent]>,
        threshold: f64,
        max_workspace_items: usize,
    ) -> SalienceDecision {
        let threshold = sanitize_threshold(threshold);
        let mut reflex_handled = Vec::new();
        let mut discarded = Vec::new();
        let mut candidates = Vec::new();
        let mut audit = Vec::new();

        for raw in events.as_ref() {
            let event = raw.sanitized();
            if event.is_urgent_reflex {
                audit.push(SalienceAudit {
                    event_id: event.event_id.clone(),
                    outcome: SalienceOutcome::ReflexFastPath,
                    reason: SalienceReason::UrgentReflexFastPath,
                    salience: event.salience,
                    threshold,
                    can_mutate_canonical_state: false,
                });
                reflex_handled.push(event);
            } else if event.salience >= threshold {
                candidates.push(event);
            } else {
                audit.push(SalienceAudit {
                    event_id: event.event_id.clone(),
                    outcome: SalienceOutcome::Discarded,
                    reason: SalienceReason::BelowSalienceThreshold,
                    salience: event.salience,
                    threshold,
                    can_mutate_canonical_state: false,
                });
                discarded.push(event);
            }
        }

        candidates.sort_by(|a, b| {
            b.salience
                .total_cmp(&a.salience)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });

        let mut promoted = Vec::new();
        for event in candidates {
            if promoted.len() < max_workspace_items {
                audit.push(SalienceAudit {
                    event_id: event.event_id.clone(),
                    outcome: SalienceOutcome::Promoted,
                    reason: SalienceReason::SalienceAtOrAboveThreshold,
                    salience: event.salience,
                    threshold,
                    can_mutate_canonical_state: false,
                });
                promoted.push(event);
            } else {
                audit.push(SalienceAudit {
                    event_id: event.event_id.clone(),
                    outcome: SalienceOutcome::Discarded,
                    reason: SalienceReason::WorkspaceBudgetExhausted,
                    salience: event.salience,
                    threshold,
                    can_mutate_canonical_state: false,
                });
                discarded.push(event);
            }
        }

        reflex_handled.sort_by(|a, b| a.event_id.cmp(&b.event_id));
        discarded.sort_by(|a, b| a.event_id.cmp(&b.event_id));
        audit.sort_by(|a, b| a.event_id.cmp(&b.event_id));

        SalienceDecision {
            promoted,
            discarded,
            reflex_handled,
            audit,
            threshold,
            max_workspace_items,
            can_mutate_canonical_state: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_safe_snapshot_is_bounded_and_degraded() {
        let snap = InteroceptionSnapshot::fail_safe();
        assert!(snap.is_valid());
        assert_eq!(snap.compute_pressure, 1.0);
        assert_eq!(snap.memory_integrity, 0.0);
        assert_eq!(snap.budget_headroom, 0.0);
        let report = ViabilityRegulator::evaluate(&snap);
        assert!(report.degrade_to_reflex);
        assert!(report.sleep_pressure_high);
        assert!(
            (SALIENCE_THRESHOLD_MIN..=SALIENCE_THRESHOLD_MAX).contains(&report.salience_threshold)
        );
    }

    #[test]
    fn report_explains_every_control_signal() {
        let snap = InteroceptionSnapshot::sanitized(0.95, 0.1, 0.2, 0.1, 0.1, 0.9, 0.05, 0.1, 0.9);
        let report = ViabilityRegulator::evaluate(&snap);
        assert!(report.sleep_pressure_high);
        assert!(report.degrade_to_reflex);
        assert!(
            report
                .reasons
                .iter()
                .any(|r| r.as_str() == "sleep_pressure_high")
        );
        assert!(
            report
                .reasons
                .iter()
                .any(|r| r.as_str() == "reflex_degradation_required")
        );
        for action in &report.maintenance_actions {
            assert!(report.reasons.iter().any(|r| matches!(
                (action, r),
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
            )));
        }
    }

    #[test]
    fn gate_ranks_by_salience_then_event_id_and_caps_workspace() {
        let events = vec![
            PerceptionEvent::background("c", "sensor", 0.5, "c"),
            PerceptionEvent::background("b", "sensor", 0.9, "b"),
            PerceptionEvent::background("a", "sensor", 0.9, "a"),
            PerceptionEvent::background("d", "sensor", 0.1, "d"),
        ];
        let decision = SalienceGate::filter_and_promote(&events, 0.4, 2);
        let ids: Vec<_> = decision
            .promoted
            .iter()
            .map(|event| event.event_id.as_str())
            .collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(decision.promoted.len(), 2);
        assert_eq!(decision.discarded.len(), 2);
        assert_eq!(
            decision.reason_for("c"),
            Some(SalienceReason::WorkspaceBudgetExhausted)
        );
        assert_eq!(
            decision.reason_for("d"),
            Some(SalienceReason::BelowSalienceThreshold)
        );
        assert!(!decision.can_mutate_canonical_state);
    }

    #[test]
    fn reflex_events_use_the_fast_path_without_a_workspace_slot() {
        let events = vec![
            PerceptionEvent::reflex("r", "sensor", 0.0, "urgent"),
            PerceptionEvent::background("b", "sensor", 1.0, "background"),
        ];
        let decision = SalienceGate::filter_and_promote(events, 0.9, 0);
        assert!(decision.promoted.is_empty());
        assert_eq!(decision.reflex_handled.len(), 1);
        assert_eq!(decision.reflex_handled[0].event_id, "r");
        assert_eq!(
            decision.reason_for("r"),
            Some(SalienceReason::UrgentReflexFastPath)
        );
        assert!(!decision.reflex_handled[0].can_mutate_canonical_state());
        assert_eq!(
            decision.reason_for("b"),
            Some(SalienceReason::WorkspaceBudgetExhausted)
        );
    }
}

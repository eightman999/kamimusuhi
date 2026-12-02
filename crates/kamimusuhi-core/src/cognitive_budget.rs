//! Deterministic cognitive-budget selection.
//!
//! Issue #12 asks for a machine-readable budget and a pure, reproducible way
//! to choose one from observable request signals. This module is that policy
//! boundary: it never performs I/O, never reads a clock, and never learns from
//! previous decisions. The same [`BudgetSignals`] always produce the same
//! [`BudgetDecision`], which keeps downstream cost and privacy claims
//! attributable.
//!
//! Two invariants are load-bearing.
//!
//! **Privacy is a floor, not a preference.** When a request is privacy
//! sensitive the chosen budget sets [`CognitiveBudget::privacy_local_only`],
//! and the tier is capped at [`DeliberationTier::Deliberate`]. Delegation and
//! deep deliberation can reach resources outside the local trust boundary, so
//! they are simply unavailable for such a request.
//!
//! **Cost is bounded by what is available.** A budget's `max_cost_usd` is
//! finite, non-negative, and never larger than the available headroom. A tier
//! that cannot be afforded is de-escalated with an explicit reason code rather
//! than silently over-spending.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Ordered depth of cognition, from cheapest to most expensive.
///
/// The ordering represents budget, not parameter count or intelligence: a
/// `Reflex` tier is a local rule, while `Deep` may span several deliberation
/// rounds. `Delegated` sits between local deliberation and deep deliberation
/// because it buys reach at a known cost and, critically, may leave the
/// machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliberationTier {
    Reflex,
    ShallowLocal,
    Deliberate,
    Delegated,
    Deep,
}

/// All tiers in ascending order; kept private so the ordering has one source
/// of truth for both comparison and de-escalation.
const TIERS: [DeliberationTier; 5] = [
    DeliberationTier::Reflex,
    DeliberationTier::ShallowLocal,
    DeliberationTier::Deliberate,
    DeliberationTier::Delegated,
    DeliberationTier::Deep,
];

impl DeliberationTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reflex => "reflex",
            Self::ShallowLocal => "shallow_local",
            Self::Deliberate => "deliberate",
            Self::Delegated => "delegated",
            Self::Deep => "deep",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Reflex => 0,
            Self::ShallowLocal => 1,
            Self::Deliberate => 2,
            Self::Delegated => 3,
            Self::Deep => 4,
        }
    }
}

impl fmt::Display for DeliberationTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a decision landed on its tier.
///
/// Every escalation and de-escalation writes one of these explicitly, so a
/// review can tell whether a budget rose because tools were needed or fell
/// because compute pressure or cost headroom bound the choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    BaselineReflex,
    EscalatedToolNeeded,
    EscalatedComplexity,
    EscalatedUncertainty,
    EscalatedDelegation,
    EscalatedDeepDeliberation,
    DeescalatedComputePressure,
    DeescalatedBudgetHeadroom,
    PrivacyLocalOnly,
}

impl ReasonCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BaselineReflex => "baseline_reflex",
            Self::EscalatedToolNeeded => "escalated_tool_needed",
            Self::EscalatedComplexity => "escalated_complexity",
            Self::EscalatedUncertainty => "escalated_uncertainty",
            Self::EscalatedDelegation => "escalated_delegation",
            Self::EscalatedDeepDeliberation => "escalated_deep_deliberation",
            Self::DeescalatedComputePressure => "deescalated_compute_pressure",
            Self::DeescalatedBudgetHeadroom => "deescalated_budget_headroom",
            Self::PrivacyLocalOnly => "privacy_local_only",
        }
    }
}

impl fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A machine-readable resource budget attached to a deliberation decision.
///
/// This is a contract, not an accounting record: it says what the caller may
/// spend, not what it did spend. Enforcement of the limits belongs to the
/// runtime that consumes it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CognitiveBudget {
    pub max_tool_rounds: u32,
    pub max_wall_ms: u64,
    pub working_memory_tokens: u32,
    pub recall_slots: usize,
    pub library_slots: usize,
    pub max_cost_usd: f64,
    pub privacy_local_only: bool,
}

/// Structural violations a caller can catch before consuming a budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BudgetError {
    #[error("max_cost_usd must be finite and non-negative")]
    NonFiniteCost,
    #[error("max_cost_usd exceeds the available headroom")]
    CostExceedsHeadroom,
}

impl CognitiveBudget {
    /// Checks the structural invariants that do not depend on the request.
    pub fn validate(&self) -> Result<(), BudgetError> {
        if !self.max_cost_usd.is_finite() || self.max_cost_usd < 0.0 {
            return Err(BudgetError::NonFiniteCost);
        }
        Ok(())
    }

    /// Checks structural invariants plus the cost ceiling for this request.
    pub fn validate_headroom(&self, headroom_usd: f64) -> Result<(), BudgetError> {
        self.validate()?;
        if self.max_cost_usd > sanitize_headroom_usd(headroom_usd) {
            return Err(BudgetError::CostExceedsHeadroom);
        }
        Ok(())
    }
}

/// Observable signals used to pick a tier. Continuous signals are normalized
/// to `0.0..=1.0`; non-finite values are treated as `0.0` rather than
/// propagating NaN into a decision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetSignals {
    pub complexity: f64,
    pub tool_needed: bool,
    pub uncertainty: f64,
    pub privacy_sensitive: bool,
    pub compute_pressure: f64,
    pub budget_headroom_usd: f64,
}

impl BudgetSignals {
    pub fn new(
        complexity: f64,
        tool_needed: bool,
        uncertainty: f64,
        privacy_sensitive: bool,
        compute_pressure: f64,
        budget_headroom_usd: f64,
    ) -> Self {
        Self {
            complexity: normalize_unit(complexity),
            tool_needed,
            uncertainty: normalize_unit(uncertainty),
            privacy_sensitive,
            compute_pressure: normalize_unit(compute_pressure),
            budget_headroom_usd: sanitize_headroom_usd(budget_headroom_usd),
        }
    }
}

/// A tier, its budget, and the explicit reasoning that produced the pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetDecision {
    pub tier: DeliberationTier,
    pub budget: CognitiveBudget,
    pub reason_code: ReasonCode,
    pub rationale: String,
}

/// Maps a non-finite or negative dollar headroom to a usable `0.0` floor.
pub fn sanitize_headroom_usd(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn normalize_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn lower_tier(tier: DeliberationTier) -> Option<DeliberationTier> {
    let lower_rank = tier.rank().checked_sub(1)?;
    TIERS.get(usize::from(lower_rank)).copied()
}

const fn tier_cost(tier: DeliberationTier) -> f64 {
    match tier {
        DeliberationTier::Reflex
        | DeliberationTier::ShallowLocal
        | DeliberationTier::Deliberate => 0.0,
        DeliberationTier::Delegated => 0.05,
        DeliberationTier::Deep => 0.25,
    }
}

const fn budget_for(tier: DeliberationTier) -> CognitiveBudget {
    match tier {
        DeliberationTier::Reflex => CognitiveBudget {
            max_tool_rounds: 0,
            max_wall_ms: 50,
            working_memory_tokens: 512,
            recall_slots: 0,
            library_slots: 0,
            max_cost_usd: tier_cost(tier),
            privacy_local_only: false,
        },
        DeliberationTier::ShallowLocal => CognitiveBudget {
            max_tool_rounds: 1,
            max_wall_ms: 250,
            working_memory_tokens: 2048,
            recall_slots: 2,
            library_slots: 1,
            max_cost_usd: tier_cost(tier),
            privacy_local_only: false,
        },
        DeliberationTier::Deliberate => CognitiveBudget {
            max_tool_rounds: 3,
            max_wall_ms: 2_000,
            working_memory_tokens: 8_192,
            recall_slots: 8,
            library_slots: 4,
            max_cost_usd: tier_cost(tier),
            privacy_local_only: false,
        },
        DeliberationTier::Delegated => CognitiveBudget {
            max_tool_rounds: 4,
            max_wall_ms: 8_000,
            working_memory_tokens: 16_384,
            recall_slots: 12,
            library_slots: 8,
            max_cost_usd: tier_cost(tier),
            privacy_local_only: false,
        },
        DeliberationTier::Deep => CognitiveBudget {
            max_tool_rounds: 8,
            max_wall_ms: 30_000,
            working_memory_tokens: 32_768,
            recall_slots: 16,
            library_slots: 12,
            max_cost_usd: tier_cost(tier),
            privacy_local_only: false,
        },
    }
}

/// Zero-allocation policy core shared by [`select_budget`] and formal proofs.
pub fn select_budget_core(
    signals: &BudgetSignals,
) -> (DeliberationTier, CognitiveBudget, ReasonCode) {
    eval_budget_policy(signals, |_| {})
}

fn eval_budget_policy(
    signals: &BudgetSignals,
    mut on_note: impl FnMut(&'static str),
) -> (DeliberationTier, CognitiveBudget, ReasonCode) {
    let complexity = normalize_unit(signals.complexity);
    let uncertainty = normalize_unit(signals.uncertainty);
    let pressure = normalize_unit(signals.compute_pressure);
    let headroom = sanitize_headroom_usd(signals.budget_headroom_usd);

    let mut tier = DeliberationTier::Reflex;
    let mut reason = ReasonCode::BaselineReflex;
    on_note("baseline reflex tier");

    if signals.tool_needed {
        if tier < DeliberationTier::ShallowLocal {
            tier = DeliberationTier::ShallowLocal;
            reason = ReasonCode::EscalatedToolNeeded;
        }
        on_note("tool use requested");
    }
    if complexity >= 0.35 {
        if tier < DeliberationTier::Deliberate {
            tier = DeliberationTier::Deliberate;
            reason = ReasonCode::EscalatedComplexity;
        }
        on_note("complexity above shallow-local threshold");
    }
    if uncertainty >= 0.70 && complexity >= 0.25 {
        if tier < DeliberationTier::Deliberate {
            tier = DeliberationTier::Deliberate;
            reason = ReasonCode::EscalatedUncertainty;
        }
        on_note("uncertainty requires local deliberation");
    }
    if pressure < 0.60 && complexity >= 0.55 {
        if tier < DeliberationTier::Delegated {
            tier = DeliberationTier::Delegated;
            reason = ReasonCode::EscalatedDelegation;
        }
        on_note("delegation candidate: complex input and low compute pressure");
    }
    if pressure < 0.40 && complexity >= 0.80 && uncertainty >= 0.50 {
        if tier < DeliberationTier::Deep {
            tier = DeliberationTier::Deep;
            reason = ReasonCode::EscalatedDeepDeliberation;
        }
        on_note("deep deliberation candidate");
    }

    // Escalation candidates are computed without privacy so that a privacy
    // override is always visible as an explicit de-escalation reason code.
    if signals.privacy_sensitive && tier > DeliberationTier::Deliberate {
        tier = DeliberationTier::Deliberate;
        reason = ReasonCode::PrivacyLocalOnly;
        on_note("privacy-sensitive input capped at local deliberation");
    }
    let pressure_cap = if pressure >= 0.90 {
        DeliberationTier::ShallowLocal
    } else if pressure >= 0.70 {
        DeliberationTier::Deliberate
    } else {
        DeliberationTier::Deep
    };
    if tier > pressure_cap {
        tier = pressure_cap;
        reason = ReasonCode::DeescalatedComputePressure;
        on_note("compute pressure de-escalation");
    }
    while let Some(lower) = lower_tier(tier) {
        if tier_cost(tier) <= headroom {
            break;
        }
        tier = lower;
        reason = ReasonCode::DeescalatedBudgetHeadroom;
        on_note("cost headroom de-escalation");
    }

    let mut budget = budget_for(tier);
    budget.max_cost_usd = budget.max_cost_usd.min(headroom);
    budget.privacy_local_only = signals.privacy_sensitive;
    (tier, budget, reason)
}

/// Selects a budget deterministically from the supplied signals.
///
/// Escalations are applied in fixed order (tool need, complexity, uncertainty,
/// delegation, depth), then privacy, compute pressure and cost headroom act as
/// caps. Each applied rule appends to `rationale`, and the last applied rule
/// becomes `reason_code`, so no escalation or de-escalation is implicit.
pub fn select_budget(signals: &BudgetSignals) -> BudgetDecision {
    let mut notes: Vec<&'static str> = Vec::new();
    let (tier, budget, reason) = eval_budget_policy(signals, |note| notes.push(note));

    BudgetDecision {
        tier,
        budget,
        reason_code: reason,
        rationale: format!(
            "{} [{}]: {}",
            tier.as_str(),
            reason.as_str(),
            notes.join("; ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_input_never_reaches_a_delegated_tier() {
        let signals = BudgetSignals::new(0.95, true, 0.9, true, 0.0, 1.0);
        let decision = select_budget(&signals);
        assert!(decision.budget.privacy_local_only);
        assert!(decision.tier <= DeliberationTier::Deliberate);
        assert_eq!(decision.reason_code, ReasonCode::PrivacyLocalOnly);
    }

    #[test]
    fn cost_never_exceeds_headroom() {
        for headroom in [0.0, 0.001, 0.05, 0.2, 1.0] {
            let signals = BudgetSignals::new(0.95, true, 0.9, false, 0.0, headroom);
            let decision = select_budget(&signals);
            assert!(decision.budget.max_cost_usd.is_finite());
            assert!(decision.budget.max_cost_usd >= 0.0);
            assert!(decision.budget.max_cost_usd <= headroom);
            assert!(decision.budget.validate_headroom(headroom).is_ok());
        }
    }

    #[test]
    fn serialization_round_trips() {
        let decision = select_budget(&BudgetSignals::new(0.8, true, 0.6, false, 0.1, 1.0));
        let json = serde_json::to_string(&decision).unwrap();
        assert_eq!(
            serde_json::from_str::<BudgetDecision>(&json).unwrap(),
            decision
        );
    }
}

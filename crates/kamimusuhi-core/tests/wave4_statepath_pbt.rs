//! Wave 4 property and comparison checks for the pure core modules.
//!
//! The properties are deliberately about boundaries rather than about a
//! particular tool registry: no delegated menu may cross the Shikigami
//! identity boundary, respect the mutating switch, present an unexecutable
//! order, or spend past the declared headroom. The final test contrasts a
//! flat lexical matcher with the state-path planner on a multi-hop chain.

use std::collections::BTreeSet;

use kamimusuhi_core::cognitive_budget::{
    BudgetDecision, BudgetSignals, CognitiveBudget, DeliberationTier, ReasonCode,
    sanitize_headroom_usd, select_budget,
};
use kamimusuhi_core::state_path::{EffectClass, PlanStatus, StatePathPlanner, ToolSpec};
use proptest::prelude::*;

const FACT_POOL: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "identity", "report",
];

fn fact() -> impl Strategy<Value = String> {
    prop::sample::select(FACT_POOL).prop_map(str::to_owned)
}

fn effect() -> impl Strategy<Value = EffectClass> {
    prop::sample::select(vec![
        EffectClass::ReadOnly,
        EffectClass::Mutating,
        EffectClass::ExternalNetwork,
        EffectClass::IdentityProtected,
    ])
}

type ToolFields = (BTreeSet<String>, BTreeSet<String>, EffectClass, Vec<String>);

fn tool_fields() -> impl Strategy<Value = ToolFields> {
    (
        prop::collection::btree_set(fact(), 0..3),
        prop::collection::btree_set(fact(), 0..3),
        effect(),
        prop::collection::vec(fact(), 0..3),
    )
}

fn set(facts: &[&str]) -> BTreeSet<String> {
    facts.iter().map(|fact| (*fact).to_owned()).collect()
}

/// A tempting identity-protected producer is always present, so the boundary
/// property cannot pass merely because no such tool was generated.
fn identity_tool() -> ToolSpec {
    ToolSpec {
        name: "zz_identity_protected".to_owned(),
        requires: BTreeSet::new(),
        produces: set(&["alpha", "beta", "gamma", "identity", "report"]),
        effect: EffectClass::IdentityProtected,
        keywords: vec!["identity".to_owned(), "report".to_owned()],
    }
}

fn registry_strategy() -> impl Strategy<Value = Vec<ToolSpec>> {
    prop::collection::vec(tool_fields(), 0..8).prop_map(|fields| {
        let mut registry: Vec<ToolSpec> = fields
            .into_iter()
            .enumerate()
            .map(|(index, (requires, produces, effect, keywords))| ToolSpec {
                name: format!("tool_{index:02}"),
                requires,
                produces,
                effect,
                keywords,
            })
            .collect();
        registry.push(identity_tool());
        registry
    })
}

fn budget_signals_strategy() -> impl Strategy<Value = BudgetSignals> {
    (
        any::<f64>(),
        any::<bool>(),
        any::<f64>(),
        any::<bool>(),
        any::<f64>(),
        any::<f64>(),
    )
        .prop_map(
            |(
                complexity,
                tool_needed,
                uncertainty,
                privacy_sensitive,
                compute_pressure,
                budget_headroom_usd,
            )| {
                BudgetSignals {
                    complexity,
                    tool_needed,
                    uncertainty,
                    privacy_sensitive,
                    compute_pressure,
                    budget_headroom_usd,
                }
            },
        )
}

fn menu_tool<'a>(registry: &'a [ToolSpec], name: &str) -> &'a ToolSpec {
    registry
        .iter()
        .find(|tool| tool.name == name)
        .expect("a planned menu must reference a registered tool")
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn identity_protected_tools_never_appear_in_a_menu(
        registry in registry_strategy(),
        current in prop::collection::btree_set(fact(), 0..4),
        goal in prop::collection::btree_set(fact(), 0..4),
        max_depth in 0usize..7,
        allow_mutating in any::<bool>(),
    ) {
        let result = StatePathPlanner::plan(&registry, &current, &goal, max_depth, allow_mutating);
        for name in &result.menu {
            prop_assert_ne!(menu_tool(&registry, name).effect, EffectClass::IdentityProtected);
        }
    }

    #[test]
    fn mutating_tools_respect_allow_mutating(
        registry in registry_strategy(),
        current in prop::collection::btree_set(fact(), 0..4),
        goal in prop::collection::btree_set(fact(), 0..4),
        max_depth in 0usize..7,
        allow_mutating in any::<bool>(),
    ) {
        let result = StatePathPlanner::plan(&registry, &current, &goal, max_depth, allow_mutating);
        for name in &result.menu {
            let tool = menu_tool(&registry, name);
            prop_assert!(tool.is_delegable(allow_mutating));
            if !allow_mutating {
                prop_assert_ne!(tool.effect, EffectClass::Mutating);
            }
        }
    }

    #[test]
    fn successful_plans_are_topologically_valid_achieve_goals_and_are_deterministic(
        registry in registry_strategy(),
        current in prop::collection::btree_set(fact(), 0..4),
        goal in prop::collection::btree_set(fact(), 0..4),
        max_depth in 0usize..7,
        allow_mutating in any::<bool>(),
    ) {
        let result = StatePathPlanner::plan(&registry, &current, &goal, max_depth, allow_mutating);
        let repeated = StatePathPlanner::plan(&registry, &current, &goal, max_depth, allow_mutating);
        prop_assert_eq!(&result, &repeated);

        if result.is_success() {
            let mut state = current.clone();
            let mut used = BTreeSet::new();
            for name in &result.menu {
                let tool = menu_tool(&registry, name);
                prop_assert!(used.insert(name.as_str()), "a menu must not repeat a tool");
                for required in &tool.requires {
                    prop_assert!(state.contains(required), "precondition must already hold");
                }
                state.extend(tool.produces.iter().cloned());
            }
            for wanted in &goal {
                prop_assert!(state.contains(wanted), "goal fact must be produced");
            }
            prop_assert_eq!(&state, &result.terminal_state);
            prop_assert!(result.menu.len() <= max_depth);
        } else {
            prop_assert!(result.menu.is_empty(), "failed plans must not be partially applied");
            prop_assert_eq!(&result.terminal_state, &current);
            prop_assert!(matches!(
                result.status,
                PlanStatus::Unreachable | PlanStatus::DepthLimit
            ));
        }
    }

    #[test]
    fn cognitive_budget_invariants_hold_for_arbitrary_signals(
        signals in budget_signals_strategy(),
    ) {
        let first = select_budget(&signals);
        let second = select_budget(&signals);
        prop_assert_eq!(&first, &second);

        let capped = sanitize_headroom_usd(signals.budget_headroom_usd);
        prop_assert!(first.budget.max_cost_usd.is_finite());
        prop_assert!(first.budget.max_cost_usd >= 0.0);
        prop_assert!(first.budget.max_cost_usd <= capped);
        prop_assert!(first.budget.validate().is_ok());
        prop_assert!(first.budget.validate_headroom(signals.budget_headroom_usd).is_ok());

        if signals.privacy_sensitive {
            prop_assert!(first.budget.privacy_local_only);
            prop_assert!(first.tier <= DeliberationTier::Deliberate);
        }
        if matches!(first.tier, DeliberationTier::Delegated | DeliberationTier::Deep) {
            prop_assert!(!signals.privacy_sensitive);
        }
        prop_assert!(!first.rationale.is_empty());

        let decision_json = serde_json::to_string(&first).expect("serialize decision");
        let decoded_decision: BudgetDecision =
            serde_json::from_str(&decision_json).expect("deserialize decision");
        prop_assert_eq!(decoded_decision, first.clone());

        let budget_json = serde_json::to_string(&first.budget).expect("serialize budget");
        let decoded_budget: CognitiveBudget =
            serde_json::from_str(&budget_json).expect("deserialize budget");
        prop_assert_eq!(decoded_budget, first.budget);
    }
}

#[test]
fn escalations_and_deescalations_emit_explicit_reason_codes() {
    let reflex = select_budget(&BudgetSignals::new(0.0, false, 0.0, false, 0.0, 1.0));
    assert_eq!(reflex.tier, DeliberationTier::Reflex);
    assert_eq!(reflex.reason_code, ReasonCode::BaselineReflex);

    let with_tool = select_budget(&BudgetSignals::new(0.0, true, 0.0, false, 0.0, 1.0));
    assert_eq!(with_tool.tier, DeliberationTier::ShallowLocal);
    assert_eq!(with_tool.reason_code, ReasonCode::EscalatedToolNeeded);

    let deep = select_budget(&BudgetSignals::new(0.9, true, 0.8, false, 0.0, 1.0));
    assert_eq!(deep.tier, DeliberationTier::Deep);
    assert_eq!(deep.reason_code, ReasonCode::EscalatedDeepDeliberation);

    let pressured = select_budget(&BudgetSignals::new(0.9, true, 0.8, false, 0.95, 1.0));
    assert_eq!(
        pressured.reason_code,
        ReasonCode::DeescalatedComputePressure
    );
    assert!(pressured.tier < deep.tier);

    let broke = select_budget(&BudgetSignals::new(0.9, true, 0.8, false, 0.0, 0.0));
    assert_eq!(broke.reason_code, ReasonCode::DeescalatedBudgetHeadroom);
    assert!(broke.budget.max_cost_usd == 0.0);

    let private = select_budget(&BudgetSignals::new(0.7, true, 0.6, true, 0.0, 1.0));
    assert_eq!(private.reason_code, ReasonCode::PrivacyLocalOnly);
    assert_eq!(private.tier, DeliberationTier::Deliberate);
    assert!(private.budget.privacy_local_only);
}

/// Approach (A): pick the first tool whose name or keywords lexically resemble
/// the goal fact. It ignores preconditions, ordering, and effect boundaries.
fn flat_lexical_menu(registry: &[ToolSpec], goal: &BTreeSet<String>) -> Vec<String> {
    let mut menu = Vec::new();
    for wanted in goal {
        let mut candidates: Vec<&ToolSpec> = registry
            .iter()
            .filter(|tool| {
                tool.name.contains(wanted)
                    || tool
                        .keywords
                        .iter()
                        .any(|keyword| keyword == wanted || wanted.contains(keyword))
            })
            .collect();
        candidates.sort_by(|left, right| left.name.cmp(&right.name));
        if let Some(tool) = candidates.first() {
            menu.push(tool.name.clone());
        }
    }
    menu
}

fn executable(
    registry: &[ToolSpec],
    current: &BTreeSet<String>,
    menu: &[String],
    goal: &BTreeSet<String>,
) -> bool {
    let mut state = current.clone();
    for name in menu {
        let tool = menu_tool(registry, name);
        if !tool.requires.is_subset(&state) {
            return false;
        }
        state.extend(tool.produces.iter().cloned());
    }
    goal.is_subset(&state)
}

fn comparison_registry() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "fetch_credential".to_owned(),
            requires: BTreeSet::new(),
            produces: set(&["credential"]),
            effect: EffectClass::ReadOnly,
            keywords: vec!["credential".to_owned()],
        },
        ToolSpec {
            name: "open_vault".to_owned(),
            requires: set(&["credential"]),
            produces: set(&["vault_open"]),
            effect: EffectClass::ReadOnly,
            keywords: vec!["vault".to_owned()],
        },
        ToolSpec {
            name: "read_report".to_owned(),
            requires: set(&["vault_open"]),
            produces: set(&["report"]),
            effect: EffectClass::ReadOnly,
            keywords: vec!["report".to_owned()],
        },
        identity_tool(),
    ]
}

#[test]
fn flat_lexical_matching_fails_where_state_path_planning_succeeds() {
    let registry = comparison_registry();
    let current = BTreeSet::new();

    // (A) selects the last hop because it mentions "report", but cannot run it.
    let goal = set(&["report"]);
    let flat = flat_lexical_menu(&registry, &goal);
    assert_eq!(flat, ["read_report"]);
    assert!(!executable(&registry, &current, &flat, &goal));

    // (C) finds the producer -> consumer -> goal chain and every precondition
    // is satisfied by the state produced earlier in the menu.
    let planned = StatePathPlanner::plan(&registry, &current, &goal, 4, false);
    assert_eq!(planned.status, PlanStatus::Planned);
    assert_eq!(
        planned.menu,
        ["fetch_credential", "open_vault", "read_report"]
    );
    assert!(executable(&registry, &current, &planned.menu, &goal));
    assert!(planned.terminal_state.contains("report"));

    // (A) happily delegates the identity-protected producer for "identity";
    // (C) refuses because the only producer is outside the boundary.
    let identity_goal = set(&["identity"]);
    let flat_identity = flat_lexical_menu(&registry, &identity_goal);
    assert_eq!(flat_identity, ["zz_identity_protected"]);
    let planned_identity = StatePathPlanner::plan(&registry, &current, &identity_goal, 4, true);
    assert!(planned_identity.menu.is_empty());
    assert_eq!(planned_identity.status, PlanStatus::Unreachable);
}

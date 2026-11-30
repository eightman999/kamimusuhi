//! Deterministic state-path planning for delegated tool menus.
//!
//! Issue #24 asks for the boundary that the FIO `io-system/shikigami.py`
//! delegation path lacked: a delegated menu is derived from facts, checked
//! against preconditions, and capped at a small set of effects. This module is
//! pure. It does not call tools, read state stores, or ask a model to choose.
//!
//! The Shikigami boundary is absolute: [`EffectClass::IdentityProtected`]
//! tools (self-identity, canonical memory, approval) never enter a delegated
//! menu, regardless of the goal or of `allow_mutating`. A caller that wants
//! such an effect must go through its own authorization path, not this
//! planner.
//!
//! Search is a breadth-first walk over fact sets. The first goal-satisfying
//! state found is therefore a minimum-length menu, and expanding tools in
//! sorted name order breaks equal-length ties deterministically by menu.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

/// What a tool is allowed to touch.
///
/// `IdentityProtected` is not merely "expensive": it is outside the
/// delegated authority boundary and is filtered unconditionally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    ReadOnly,
    Mutating,
    ExternalNetwork,
    IdentityProtected,
}

impl EffectClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Mutating => "mutating",
            Self::ExternalNetwork => "external_network",
            Self::IdentityProtected => "identity_protected",
        }
    }
}

/// A declarative tool description: the facts it needs, the facts it produces,
/// and the effect boundary it crosses. Keywords are advisory only; planning
/// uses `requires` and `produces`, never lexical similarity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub requires: BTreeSet<String>,
    pub produces: BTreeSet<String>,
    pub effect: EffectClass,
    pub keywords: Vec<String>,
}

impl ToolSpec {
    /// Whether this tool may appear in a delegated menu at all.
    pub fn is_delegable(&self, allow_mutating: bool) -> bool {
        if self.effect == EffectClass::IdentityProtected {
            return false;
        }
        allow_mutating || self.effect != EffectClass::Mutating
    }
}

/// Why a planning call ended in the state it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    AlreadySatisfied,
    Planned,
    Unreachable,
    DepthLimit,
}

impl PlanStatus {
    pub const fn is_success(self) -> bool {
        matches!(self, Self::AlreadySatisfied | Self::Planned)
    }
}

/// The ordered tool menu plus the state it reaches.
///
/// Failed plans carry an empty menu and the unchanged current state; they are
/// never partially applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanResult {
    pub menu: Vec<String>,
    pub terminal_state: BTreeSet<String>,
    pub status: PlanStatus,
}

impl PlanResult {
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    fn failure(status: PlanStatus, current_state: &BTreeSet<String>) -> Self {
        Self {
            menu: Vec::new(),
            terminal_state: current_state.clone(),
            status,
        }
    }
}

/// Stateless planner for delegated menus.
#[derive(Debug, Clone, Copy, Default)]
pub struct StatePathPlanner;

impl StatePathPlanner {
    /// Finds the shortest ordered menu that reaches `goal_facts` from
    /// `current_state`.
    ///
    /// Tools outside the delegated boundary are removed first. Each tool is
    /// applicable when its `requires` are all present; applying it unions its
    /// `produces` into the state. States already visited and no-op applications
    /// are skipped, which terminates cycles. Equal-length menus are broken by
    /// tool name, and no menu exceeds `max_depth` steps.
    pub fn plan(
        registry: &[ToolSpec],
        current_state: &BTreeSet<String>,
        goal_facts: &BTreeSet<String>,
        max_depth: usize,
        allow_mutating: bool,
    ) -> PlanResult {
        if goal_facts.is_subset(current_state) {
            return PlanResult {
                menu: Vec::new(),
                terminal_state: current_state.clone(),
                status: PlanStatus::AlreadySatisfied,
            };
        }

        let mut tools: Vec<&ToolSpec> = registry
            .iter()
            .filter(|tool| tool.is_delegable(allow_mutating))
            .collect();
        tools.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.requires.cmp(&right.requires))
                .then_with(|| left.produces.cmp(&right.produces))
                .then_with(|| left.effect.cmp(&right.effect))
                .then_with(|| left.keywords.cmp(&right.keywords))
        });

        let mut visited: BTreeSet<BTreeSet<String>> = BTreeSet::new();
        visited.insert(current_state.clone());
        let mut frontier: VecDeque<(BTreeSet<String>, Vec<String>)> = VecDeque::new();
        frontier.push_back((current_state.clone(), Vec::new()));
        let mut depth_limited = false;

        while let Some((state, menu)) = frontier.pop_front() {
            if menu.len() >= max_depth {
                depth_limited = true;
                continue;
            }
            for tool in &tools {
                if !tool.requires.is_subset(&state) {
                    continue;
                }
                let mut next = state.clone();
                let previous_len = next.len();
                next.extend(tool.produces.iter().cloned());
                if next.len() == previous_len || !visited.insert(next.clone()) {
                    continue;
                }
                let mut next_menu = menu.clone();
                next_menu.push(tool.name.clone());
                if goal_facts.is_subset(&next) {
                    return PlanResult {
                        menu: next_menu,
                        terminal_state: next,
                        status: PlanStatus::Planned,
                    };
                }
                frontier.push_back((next, next_menu));
            }
        }

        let status = if depth_limited {
            PlanStatus::DepthLimit
        } else {
            PlanStatus::Unreachable
        };
        PlanResult::failure(status, current_state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, requires: &[&str], produces: &[&str], effect: EffectClass) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            requires: requires.iter().map(|fact| (*fact).to_owned()).collect(),
            produces: produces.iter().map(|fact| (*fact).to_owned()).collect(),
            effect,
            keywords: Vec::new(),
        }
    }

    fn set(facts: &[&str]) -> BTreeSet<String> {
        facts.iter().map(|fact| (*fact).to_owned()).collect()
    }

    #[test]
    fn identity_protected_producer_is_never_used() {
        let registry = [
            tool("identity", &[], &["goal"], EffectClass::IdentityProtected),
            tool("plain", &["seed"], &["goal"], EffectClass::ReadOnly),
        ];
        let plan = StatePathPlanner::plan(&registry, &set(&["seed"]), &set(&["goal"]), 4, true);
        assert_eq!(plan.menu, ["plain"]);
    }

    #[test]
    fn equal_length_menus_tie_break_by_name() {
        let registry = [
            tool("z_produce", &[], &["goal"], EffectClass::ReadOnly),
            tool("a_produce", &[], &["goal"], EffectClass::ReadOnly),
        ];
        let plan = StatePathPlanner::plan(&registry, &BTreeSet::new(), &set(&["goal"]), 4, true);
        assert_eq!(plan.menu, ["a_produce"]);
    }

    #[test]
    fn cycles_and_missing_producers_terminate_without_a_menu() {
        let registry = [
            tool("a", &["b"], &["a"], EffectClass::ReadOnly),
            tool("b", &["a"], &["b"], EffectClass::ReadOnly),
        ];
        let plan = StatePathPlanner::plan(&registry, &set(&["a"]), &set(&["missing"]), 8, true);
        assert_eq!(plan.status, PlanStatus::Unreachable);
        assert!(plan.menu.is_empty());
    }
}

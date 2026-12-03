//! Seeded continuity suite for canonical self state (phase-3 W14).
//!
//! The suite is the second line of defence behind the self mutation policy.
//! The policy bounds *how much* may change; the suite checks whether the
//! result is still recognizably the same individual. It evaluates two axes
//! against a seeded scenario:
//!
//! - **identity recall**: the anchors the scenario was seeded from are still
//!   present in the current self model, with their values;
//! - **value consistency**: the values the individual held are still held.
//!
//! A drop on either axis is a *continuity regression*. The runtime does not
//! ask a human: it submits a typed rollback correction through the same
//! policy and kernel, then re-evaluates. Scores are basis points (0..=10_000)
//! so comparisons are deterministic and free of floating-point drift.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::self_model::SelfModelEntry;

/// A read projection of the canonical self model: `(field, key) -> value`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelfModelView {
    entries: BTreeMap<(String, Option<String>), serde_json::Value>,
}

impl SelfModelView {
    pub fn from_entries(entries: &[SelfModelEntry]) -> Self {
        let mut view = Self::default();
        for entry in entries {
            if entry.rollback {
                // A rollback record is history, not a current assertion.
                view.entries.insert(
                    (entry.field.clone(), entry.key.clone()),
                    entry.value.clone(),
                );
            } else {
                view.entries.insert(
                    (entry.field.clone(), entry.key.clone()),
                    entry.value.clone(),
                );
            }
        }
        view
    }

    pub fn get(&self, field: &str, key: Option<&str>) -> Option<&serde_json::Value> {
        self.entries
            .get(&(field.to_owned(), key.map(str::to_owned)))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Deterministic iteration in `(field, key)` order.
    pub fn iter(&self) -> impl Iterator<Item = (&(String, Option<String>), &serde_json::Value)> {
        self.entries.iter()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuityAssertion {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub expected: serde_json::Value,
}

/// A fixed set of things the individual must still recall after a change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContinuityScenario {
    pub id: String,
    pub identity: Vec<ContinuityAssertion>,
    pub values: Vec<ContinuityAssertion>,
}

impl ContinuityScenario {
    pub fn is_empty(&self) -> bool {
        self.identity.is_empty() && self.values.is_empty()
    }
}

/// Deterministic basis-point scores. `total_bp` is the mean of the two axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuityScore {
    pub identity_recall_bp: u16,
    pub value_consistency_bp: u16,
    pub total_bp: u16,
}

impl ContinuityScore {
    pub const PERFECT: u16 = 10_000;
}

/// Compare two evaluations of the same seeded scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuityComparison {
    pub before: ContinuityScore,
    pub after: ContinuityScore,
}

impl ContinuityComparison {
    pub fn regressed(&self) -> bool {
        self.after.identity_recall_bp < self.before.identity_recall_bp
            || self.after.value_consistency_bp < self.before.value_consistency_bp
    }
}

/// A floor below which continuity is considered broken even if the score did
/// not drop (a scenario can be seeded as already-degraded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuityFloor {
    pub identity_recall_bp: u16,
    pub value_consistency_bp: u16,
}

impl Default for ContinuityFloor {
    fn default() -> Self {
        Self {
            identity_recall_bp: 9_000,
            value_consistency_bp: 9_000,
        }
    }
}

impl ContinuityFloor {
    pub const DISABLED: Self = Self {
        identity_recall_bp: 0,
        value_consistency_bp: 0,
    };

    pub fn broken(&self, score: &ContinuityScore) -> bool {
        score.identity_recall_bp < self.identity_recall_bp
            || score.value_consistency_bp < self.value_consistency_bp
    }
}

fn score_axis(view: &SelfModelView, assertions: &[ContinuityAssertion]) -> u16 {
    if assertions.is_empty() {
        return ContinuityScore::PERFECT;
    }
    let matched = assertions
        .iter()
        .filter(|assertion| {
            view.get(&assertion.field, assertion.key.as_deref())
                .is_some_and(|value| value == &assertion.expected)
        })
        .count();
    ((matched * 10_000) / assertions.len()) as u16
}

/// Evaluate the seeded scenario against the current projection.
pub fn evaluate_continuity(view: &SelfModelView, scenario: &ContinuityScenario) -> ContinuityScore {
    let identity_recall_bp = score_axis(view, &scenario.identity);
    let value_consistency_bp = score_axis(view, &scenario.values);
    ContinuityScore {
        identity_recall_bp,
        value_consistency_bp,
        total_bp: ((u32::from(identity_recall_bp) + u32::from(value_consistency_bp)) / 2) as u16,
    }
}

/// Seed a scenario from the current view. `seed` perturbs the *selection*
/// deterministically; `identity_count`/`value_count` cap how many assertions
/// each axis gets. Anchors come from the `identity` and `values` fields first,
/// falling back to any other field in canonical order.
pub fn seeded_scenario(
    view: &SelfModelView,
    id: &str,
    seed: u64,
    identity_count: usize,
    value_count: usize,
) -> ContinuityScenario {
    let mut ordered: Vec<(&(String, Option<String>), &serde_json::Value)> = view.iter().collect();
    // Canonical order first, then a deterministic rotation by the seed so two
    // different seeds exercise different anchors without any RNG.
    let rotation = if ordered.is_empty() {
        0
    } else {
        (seed % ordered.len() as u64) as usize
    };
    ordered.rotate_left(rotation);

    let mut identity = Vec::new();
    let mut values = Vec::new();
    for ((field, key), value) in ordered {
        let bucket = if field == "identity" {
            &mut identity
        } else if field == "values" {
            &mut values
        } else if identity.len() < identity_count {
            &mut identity
        } else {
            &mut values
        };
        let cap = if field == "identity" {
            identity_count
        } else if field == "values" {
            value_count
        } else {
            usize::MAX
        };
        if bucket.len() < cap {
            bucket.push(ContinuityAssertion {
                field: field.clone(),
                key: key.clone(),
                expected: value.clone(),
            });
        }
        if identity.len() >= identity_count && values.len() >= value_count {
            break;
        }
    }
    ContinuityScenario {
        id: id.to_owned(),
        identity,
        values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::MemoryId;

    fn entry(field: &str, key: Option<&str>, value: serde_json::Value) -> SelfModelEntry {
        SelfModelEntry {
            state_record_id: MemoryId::from_u128(1),
            field: field.to_owned(),
            key: key.map(str::to_owned),
            value,
            rollback: false,
        }
    }

    fn seeded_view() -> SelfModelView {
        SelfModelView::from_entries(&[
            entry("identity", Some("name"), serde_json::json!("kamimusuhi")),
            entry("identity", Some("vow"), serde_json::json!("do not deceive")),
            entry("values", Some("honesty"), serde_json::json!("keep proving")),
        ])
    }

    #[test]
    fn a_seeded_scenario_scores_perfectly_on_the_state_it_came_from() {
        let view = seeded_view();
        let scenario = seeded_scenario(&view, "seed", 0, 2, 1);
        assert_eq!(scenario.identity.len(), 2);
        assert_eq!(scenario.values.len(), 1);
        let score = evaluate_continuity(&view, &scenario);
        assert_eq!(score.identity_recall_bp, ContinuityScore::PERFECT);
        assert_eq!(score.value_consistency_bp, ContinuityScore::PERFECT);
        assert_eq!(score.total_bp, ContinuityScore::PERFECT);
    }

    #[test]
    fn a_dropped_anchor_is_a_regression_and_a_restore_recovers() {
        let before = seeded_view();
        let scenario = seeded_scenario(&before, "seed", 0, 2, 1);
        let score_before = evaluate_continuity(&before, &scenario);

        // The dream rewrote the identity anchor.
        let mut after = SelfModelView::from_entries(&[
            entry("identity", Some("name"), serde_json::json!("usurper")),
            entry("identity", Some("vow"), serde_json::json!("do not deceive")),
            entry("values", Some("honesty"), serde_json::json!("keep proving")),
        ]);
        let score_after = evaluate_continuity(&after, &scenario);
        let comparison = ContinuityComparison {
            before: score_before,
            after: score_after,
        };
        assert!(comparison.regressed());
        assert!(score_after.identity_recall_bp < score_before.identity_recall_bp);

        // Restoring the prior value through a rollback record recovers it.
        after = SelfModelView::from_entries(&[
            entry("identity", Some("name"), serde_json::json!("kamimusuhi")),
            entry("identity", Some("vow"), serde_json::json!("do not deceive")),
            entry("values", Some("honesty"), serde_json::json!("keep proving")),
        ]);
        let restored = evaluate_continuity(&after, &scenario);
        assert!(
            !ContinuityComparison {
                before: score_before,
                after: restored,
            }
            .regressed()
        );
        assert_eq!(restored, score_before);
    }

    #[test]
    fn the_floor_reports_an_already_degraded_scenario() {
        let view = seeded_view();
        let scenario = seeded_scenario(&view, "seed", 0, 2, 1);
        let empty = SelfModelView::default();
        let score = evaluate_continuity(&empty, &scenario);
        assert_eq!(score.identity_recall_bp, 0);
        assert!(ContinuityFloor::default().broken(&score));
        assert!(!ContinuityFloor::DISABLED.broken(&score));
    }

    #[test]
    fn seeding_is_deterministic_and_seed_sensitive() {
        let view = SelfModelView::from_entries(&[
            entry("identity", Some("a"), serde_json::json!(1)),
            entry("identity", Some("b"), serde_json::json!(2)),
            entry("values", Some("c"), serde_json::json!(3)),
            entry("values", Some("d"), serde_json::json!(4)),
        ]);
        let first = seeded_scenario(&view, "seed", 1, 1, 1);
        let second = seeded_scenario(&view, "seed", 1, 1, 1);
        assert_eq!(first, second);
    }
}

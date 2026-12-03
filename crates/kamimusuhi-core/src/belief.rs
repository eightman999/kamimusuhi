//! Typed Claim → Belief dependency graph (phase-3 W12).
//!
//! A *claim* is a canonical state record grounded in evidence lineage only
//! (it cites evidence, not other state). A *belief* is canonical state derived
//! from other state — upstream claims or beliefs — and carries explicit
//! [`DerivationProvenance`] naming those upstream records and the rule that
//! produced it (architecture §7.3, §12).
//!
//! The distinction is in the type system, not in payload text: a belief is
//! [`NodeKind::Belief`] with provenance, a claim is [`NodeKind::Claim`] with
//! none. The graph is the single source of truth for the *acyclic* dependency
//! structure and for computing the downstream closure that propagation walks
//! when an upstream record changes or is removed (never silent divergence).
//!
//! The graph is append-biased: a node is inserted once, a claim may be
//! upgraded to a belief, and every insert re-checks acyclicity. The durable
//! store persists the same edges in `state_derivations` and reuses the closure
//! semantics here as its reference model.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ids::MemoryId;
use crate::mutation::UnknownVocabulary;

/// How a belief was derived from its upstream state records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivationRule {
    /// Generalisation over one or more claims/beliefs.
    Abstraction,
    /// Direct logical consequence of the upstream state.
    Inference,
    /// Merging or consolidating upstream state.
    Consolidation,
    /// Reinterpreting upstream state without rewriting it (architecture 7.3).
    Reinterpretation,
    /// Recombining upstream episodes into a hypothesis that none of them
    /// states alone (phase-3 W14 dream lane).
    Recombination,
}

impl DerivationRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Abstraction => "abstraction",
            Self::Inference => "inference",
            Self::Consolidation => "consolidation",
            Self::Reinterpretation => "reinterpretation",
            Self::Recombination => "recombination",
        }
    }
}

impl fmt::Display for DerivationRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DerivationRule {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "abstraction" => Self::Abstraction,
            "inference" => Self::Inference,
            "consolidation" => Self::Consolidation,
            "reinterpretation" => Self::Reinterpretation,
            "recombination" => Self::Recombination,
            other => return Err(UnknownVocabulary::new("derivation_rule", other)),
        })
    }
}

/// Provenance of a belief: the upstream state records it was derived from and
/// the rule that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivationProvenance {
    pub rule: DerivationRule,
    /// Upstream state records (claims or beliefs). Never empty for a belief.
    pub upstream_state_record_ids: Vec<MemoryId>,
}

impl DerivationProvenance {
    /// Structural validation independent of any store: a belief must cite at
    /// least one non-nil upstream record. Cycle and existence checks need the
    /// graph and are [`BeliefGraph::insert_belief`]'s job.
    pub fn validate(&self) -> Result<(), BeliefGraphError> {
        if self.upstream_state_record_ids.is_empty() {
            return Err(BeliefGraphError::EmptyUpstream);
        }
        if self.upstream_state_record_ids.iter().any(|id| id.is_nil()) {
            return Err(BeliefGraphError::NilUpstream);
        }
        Ok(())
    }
}

/// A directed edge in the durable derivation graph: `derived` depends on
/// `upstream` under `rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivationEdge {
    pub derived_state_record_id: MemoryId,
    pub upstream_state_record_id: MemoryId,
    pub rule: DerivationRule,
}

/// Whether a node is a claim or a belief.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    /// Evidence-derived: grounded in evidence lineage only.
    Claim,
    /// State-derived: produced by interpreting other state.
    Belief { rule: DerivationRule },
}

impl NodeKind {
    pub const fn is_belief(self) -> bool {
        matches!(self, Self::Belief { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BeliefGraphError {
    #[error("a belief must cite at least one upstream state record")]
    EmptyUpstream,
    #[error("a belief cites a nil upstream state record")]
    NilUpstream,
    #[error("state record id is nil")]
    NilNode,
    #[error("state record {0} is already a belief")]
    AlreadyExists(MemoryId),
    #[error("upstream state record {0} does not exist in the graph")]
    UnknownUpstream(MemoryId),
    #[error("a belief cannot depend on itself ({0})")]
    SelfReference(MemoryId),
    #[error("derivation would create a cycle involving {state_record_id}")]
    Cycle { state_record_id: MemoryId },
}

/// A directed acyclic graph of Claim → Belief derivations.
///
/// Edges point from a derived node to its upstream node (the node it depends
/// on). The graph guarantees acyclicity: every [`Self::insert_belief`] rejects
/// an upstream that already (transitively) depends on the node being inserted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeliefGraph {
    nodes: BTreeMap<MemoryId, NodeKind>,
    /// derived node id → its upstream node ids.
    upstream: BTreeMap<MemoryId, Vec<MemoryId>>,
    /// upstream node id → the derived nodes that depend on it.
    dependents: BTreeMap<MemoryId, BTreeSet<MemoryId>>,
}

impl BeliefGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn contains(&self, id: MemoryId) -> bool {
        self.nodes.contains_key(&id)
    }

    pub fn get(&self, id: MemoryId) -> Option<NodeKind> {
        self.nodes.get(&id).copied()
    }

    /// All node ids in ascending order.
    pub fn node_ids(&self) -> Vec<MemoryId> {
        self.nodes.keys().copied().collect()
    }

    /// Upstream nodes of `id`, in insertion order (empty for a claim).
    pub fn upstream_of(&self, id: MemoryId) -> Vec<MemoryId> {
        self.upstream.get(&id).cloned().unwrap_or_default()
    }

    /// Insert a claim (no upstream). Re-inserting the same claim is a no-op.
    pub fn insert_claim(&mut self, id: MemoryId) -> Result<(), BeliefGraphError> {
        if id.is_nil() {
            return Err(BeliefGraphError::NilNode);
        }
        match self.nodes.get(&id) {
            Some(NodeKind::Claim) => Ok(()),
            Some(NodeKind::Belief { .. }) => Err(BeliefGraphError::AlreadyExists(id)),
            None => {
                self.nodes.insert(id, NodeKind::Claim);
                Ok(())
            }
        }
    }

    /// Insert a belief, upgrading an existing claim in place if present.
    ///
    /// Rejects nil ids, empty/nil upstream, self-reference, unknown upstream,
    /// and any upstream that would close a cycle through the new edges.
    pub fn insert_belief(
        &mut self,
        id: MemoryId,
        rule: DerivationRule,
        upstream_ids: Vec<MemoryId>,
    ) -> Result<(), BeliefGraphError> {
        if id.is_nil() {
            return Err(BeliefGraphError::NilNode);
        }
        if upstream_ids.is_empty() {
            return Err(BeliefGraphError::EmptyUpstream);
        }
        if upstream_ids.iter().any(|u| u.is_nil()) {
            return Err(BeliefGraphError::NilUpstream);
        }
        if let Some(NodeKind::Belief { .. }) = self.nodes.get(&id) {
            return Err(BeliefGraphError::AlreadyExists(id));
        }

        let mut dedup: Vec<MemoryId> = Vec::with_capacity(upstream_ids.len());
        for u in upstream_ids {
            if !dedup.contains(&u) {
                dedup.push(u);
            }
        }
        if dedup.contains(&id) {
            return Err(BeliefGraphError::SelfReference(id));
        }
        for u in &dedup {
            if !self.nodes.contains_key(u) {
                return Err(BeliefGraphError::UnknownUpstream(*u));
            }
        }
        // Adding edges `id -> u`. This creates a cycle iff some upstream `u`
        // already (transitively) depends on `id`.
        let closure = self.downstream_closure(id);
        for u in &dedup {
            if closure.contains(u) {
                return Err(BeliefGraphError::Cycle {
                    state_record_id: id,
                });
            }
        }

        self.nodes.insert(id, NodeKind::Belief { rule });
        for u in &dedup {
            self.dependents.entry(*u).or_default().insert(id);
        }
        self.upstream.insert(id, dedup);
        Ok(())
    }

    /// Transitive downstream of `id`: every node that (transitively) depends
    /// on `id`, excluding `id` itself, in ascending order.
    pub fn downstream_closure(&self, id: MemoryId) -> Vec<MemoryId> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<MemoryId> = vec![id];
        while let Some(n) = stack.pop() {
            if let Some(deps) = self.dependents.get(&n) {
                for d in deps {
                    if seen.insert(*d) {
                        stack.push(*d);
                    }
                }
            }
        }
        seen.into_iter().collect()
    }

    /// Whether the graph contains no dependency cycle. The graph is acyclic
    /// iff no node is its own transitive dependent.
    pub fn is_acyclic(&self) -> bool {
        self.nodes
            .keys()
            .all(|&id| !self.downstream_closure(id).contains(&id))
    }

    /// Remove `id` and its transitive downstream, returning the removed ids
    /// (including `id`) in ascending order. This is the reference model for
    /// upstream-deletion propagation: removing an upstream takes what depends
    /// on it out of the graph rather than leaving an orphan.
    pub fn remove(&mut self, id: MemoryId) -> Result<Vec<MemoryId>, BeliefGraphError> {
        if !self.nodes.contains_key(&id) {
            return Err(BeliefGraphError::UnknownUpstream(id));
        }
        let mut removed: BTreeSet<MemoryId> = BTreeSet::new();
        let mut stack: Vec<MemoryId> = vec![id];
        while let Some(n) = stack.pop() {
            if removed.insert(n)
                && let Some(deps) = self.dependents.get(&n)
            {
                stack.extend(deps.iter().copied());
            }
        }
        // Break edges from removed nodes into their (possibly surviving) upstreams.
        for n in &removed {
            if let Some(ups) = self.upstream.get(n) {
                for u in ups {
                    if let Some(deps) = self.dependents.get_mut(u) {
                        deps.remove(n);
                    }
                }
            }
        }
        for n in &removed {
            self.nodes.remove(n);
            self.upstream.remove(n);
            self.dependents.remove(n);
        }
        Ok(removed.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(v: u128) -> MemoryId {
        MemoryId::from_u128(v)
    }

    #[test]
    fn a_claim_has_no_upstream_and_is_not_a_belief() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        assert_eq!(graph.get(id(1)), Some(NodeKind::Claim));
        assert!(graph.upstream_of(id(1)).is_empty());
        assert!(!graph.get(id(1)).unwrap().is_belief());
    }

    #[test]
    fn reinserting_the_same_claim_is_a_noop() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph.insert_claim(id(1)).unwrap();
        assert_eq!(graph.len(), 1);
    }

    #[test]
    fn a_belief_records_its_rule_and_upstream() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph
            .insert_belief(id(2), DerivationRule::Inference, vec![id(1)])
            .unwrap();
        assert_eq!(
            graph.get(id(2)),
            Some(NodeKind::Belief {
                rule: DerivationRule::Inference
            })
        );
        assert_eq!(graph.upstream_of(id(2)), vec![id(1)]);
        assert!(graph.get(id(2)).unwrap().is_belief());
    }

    #[test]
    fn empty_upstream_is_rejected() {
        let mut graph = BeliefGraph::new();
        let err = graph
            .insert_belief(id(1), DerivationRule::Inference, Vec::new())
            .unwrap_err();
        assert_eq!(err, BeliefGraphError::EmptyUpstream);
    }

    #[test]
    fn nil_upstream_and_nil_node_are_rejected() {
        let mut graph = BeliefGraph::new();
        assert_eq!(
            graph
                .insert_belief(id(1), DerivationRule::Inference, vec![id(0)])
                .unwrap_err(),
            BeliefGraphError::NilUpstream
        );
        assert_eq!(
            graph.insert_claim(id(0)).unwrap_err(),
            BeliefGraphError::NilNode
        );
    }

    #[test]
    fn self_reference_is_rejected() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        let err = graph
            .insert_belief(id(1), DerivationRule::Inference, vec![id(1)])
            .unwrap_err();
        assert_eq!(err, BeliefGraphError::SelfReference(id(1)));
    }

    #[test]
    fn unknown_upstream_is_rejected() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        let err = graph
            .insert_belief(id(2), DerivationRule::Inference, vec![id(9)])
            .unwrap_err();
        assert_eq!(err, BeliefGraphError::UnknownUpstream(id(9)));
    }

    #[test]
    fn a_cycle_is_rejected() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph.insert_claim(id(2)).unwrap();
        // 3 depends on 1 and 2.
        graph
            .insert_belief(id(3), DerivationRule::Inference, vec![id(1), id(2)])
            .unwrap();
        // Upgrading claim 1 into a belief that depends on 3 closes 1 -> 3 -> 1.
        let err = graph
            .insert_belief(id(1), DerivationRule::Inference, vec![id(3)])
            .unwrap_err();
        assert!(matches!(err, BeliefGraphError::Cycle { state_record_id: n } if n == id(1)));
    }

    #[test]
    fn reinserting_a_belief_is_rejected() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph
            .insert_belief(id(2), DerivationRule::Inference, vec![id(1)])
            .unwrap();
        assert_eq!(
            graph
                .insert_belief(id(2), DerivationRule::Abstraction, vec![id(1)])
                .unwrap_err(),
            BeliefGraphError::AlreadyExists(id(2))
        );
    }

    #[test]
    fn downstream_closure_is_transitive_and_excludes_self() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph
            .insert_belief(id(2), DerivationRule::Inference, vec![id(1)])
            .unwrap();
        graph
            .insert_belief(id(3), DerivationRule::Consolidation, vec![id(2)])
            .unwrap();
        assert_eq!(graph.downstream_closure(id(1)), vec![id(2), id(3)]);
        assert_eq!(graph.downstream_closure(id(2)), vec![id(3)]);
        assert!(graph.downstream_closure(id(3)).is_empty());
    }

    #[test]
    fn diamond_dependents_appear_once() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph.insert_claim(id(2)).unwrap();
        graph
            .insert_belief(id(3), DerivationRule::Inference, vec![id(1), id(2)])
            .unwrap();
        graph
            .insert_belief(id(4), DerivationRule::Inference, vec![id(2)])
            .unwrap();
        assert_eq!(graph.downstream_closure(id(2)), vec![id(3), id(4)]);
    }

    #[test]
    fn remove_returns_transitive_downstream_and_keeps_survivors() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph.insert_claim(id(2)).unwrap();
        graph
            .insert_belief(id(3), DerivationRule::Inference, vec![id(1), id(2)])
            .unwrap();
        let removed = graph.remove(id(1)).unwrap();
        assert_eq!(removed, vec![id(1), id(3)]);
        // 2 did not depend on 1, so it survives.
        assert!(graph.contains(id(2)));
        assert!(!graph.contains(id(1)));
        assert!(!graph.contains(id(3)));
        assert!(graph.is_acyclic());
    }

    #[test]
    fn removing_an_unknown_node_is_an_error() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        assert_eq!(
            graph.remove(id(9)).unwrap_err(),
            BeliefGraphError::UnknownUpstream(id(9))
        );
    }

    #[test]
    fn a_valid_graph_is_acyclic() {
        let mut graph = BeliefGraph::new();
        graph.insert_claim(id(1)).unwrap();
        graph.insert_claim(id(2)).unwrap();
        graph
            .insert_belief(id(3), DerivationRule::Inference, vec![id(1), id(2)])
            .unwrap();
        graph
            .insert_belief(id(4), DerivationRule::Consolidation, vec![id(3)])
            .unwrap();
        assert!(graph.is_acyclic());
    }

    #[test]
    fn vocabulary_round_trips() {
        for rule in [
            DerivationRule::Abstraction,
            DerivationRule::Inference,
            DerivationRule::Consolidation,
            DerivationRule::Reinterpretation,
            DerivationRule::Recombination,
        ] {
            assert_eq!(rule.as_str().parse::<DerivationRule>().unwrap(), rule);
        }
        assert!("guess".parse::<DerivationRule>().is_err());
    }
}

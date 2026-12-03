//! Dream cycle and autonomous self-domain mutation (phase-3 W14).
//!
//! Dream is the second offline half of the cognition loop, beside
//! [`crate::sleep`]: it recombines selected episodes into hypotheses none of
//! them states alone, verifies each against the current store, and routes the
//! outcome — a derived memory belief, a bounded self-model revision, or
//! nothing. The design constraints that make this safe:
//!
//! - every output is a typed proposal submitted through the ordinary
//!   proposal → policy → kernel commit path — dream content can never write
//!   canonical state directly, and it is permanently labelled internally
//!   generated (`internal_generated`/`origin_class`/`via` = dream);
//! - it is deterministic and idempotent: the same store state plans the same
//!   recombination pairs, and identical recombinations share an idempotency
//!   key so the kernel, not runtime bookkeeping, is the duplicate firewall;
//! - the self lane is rate-limited and magnitude-bounded by
//!   [`kamimusuhi_core::self_model::SelfMutationPolicyV1`], never touches
//!   identity anchors, and every application is followed by a seeded
//!   continuity comparison whose regression triggers an automatic rollback;
//! - the cycle respects the writer closure exactly like sleep: exclusive
//!   identity lease, directory writer lock, fresh writer epoch.

use std::collections::BTreeSet;

use kamimusuhi_core::belief::{DerivationProvenance, DerivationRule};
use kamimusuhi_core::continuity::ContinuityStore;
use kamimusuhi_core::dream::{
    ConsistencyVerdict, DreamHypothesis, DreamProvenance, DreamRoute, ReconsolidationDecision,
    ReconsolidationPolicy, tokens,
};
use kamimusuhi_core::evidence::{EvidenceKind, EvidenceRelation};
use kamimusuhi_core::ids::{EvidenceId, MemoryId, ProposalId};
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository, StateLookup, StateRecord};
use kamimusuhi_core::mutation::{MutationDomain, MutationOperation, MutationProposal, OriginClass};
use kamimusuhi_core::self_continuity::{
    ContinuityComparison, ContinuityFloor, SelfModelView, evaluate_continuity, seeded_scenario,
};
use kamimusuhi_core::self_model::SelfMutationPolicyV1;
use kamimusuhi_core::self_model::{
    SELF_INTERNAL_ORIGIN, SELF_MODEL_SCHEMA, SelfModelCandidate, change_magnitude,
};
use kamimusuhi_core::trace::{TraceCorrelation, TraceEventKind};
use serde::Serialize;

use crate::c0::{ensure_writer, narrate};
use crate::{Runtime, RuntimeError};

/// Self fields the dream lane may autonomously revise. Identity is
/// deliberately absent: identity anchors are continuity material and are
/// never rewritten by a dream.
const SELF_REVISABLE_FIELDS: [&str; 4] = ["values", "active_goals", "capabilities", "limitations"];

/// Deterministic dream thresholds and bounds (policy v0).
///
/// Every field is a constant of the policy, not a judgement: given the same
/// store state the same dreams come out, on every machine, forever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamPolicyV0 {
    /// At most this many episodic records enter one recombination.
    pub max_sources_per_dream: usize,
    /// At most this many dreams are planned per cycle.
    pub max_dreams_per_cycle: usize,
    /// At most this many current episodic records are scanned per cycle.
    pub scan_limit: usize,
    /// The update-vs-differentiation axis thresholds.
    pub reconsolidation: ReconsolidationPolicy,
    /// Continuity floor below which a self application is rolled back even
    /// if the seeded comparison did not strictly regress.
    pub continuity_floor: ContinuityFloor,
    /// How many identity assertions the seeded continuity scenario pins.
    pub identity_assertions: usize,
    /// How many value assertions the seeded continuity scenario pins.
    pub value_assertions: usize,
}

impl Default for DreamPolicyV0 {
    fn default() -> Self {
        Self {
            max_sources_per_dream: 4,
            max_dreams_per_cycle: 4,
            scan_limit: 128,
            reconsolidation: ReconsolidationPolicy::default(),
            continuity_floor: ContinuityFloor::default(),
            identity_assertions: 4,
            value_assertions: 4,
        }
    }
}

/// One planned dream: the hypothesis plus the recombined sources.
#[derive(Debug, Clone, PartialEq)]
pub struct DreamPlan {
    pub hypothesis: DreamHypothesis,
    /// The recombined episodic records, in canonical order.
    pub sources: Vec<MemoryId>,
    /// The subject both sources share, when they have one.
    pub subject_key: Option<String>,
}

/// What one dream cycle did. Counts and labels only: no payload text.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DreamCycleReport {
    pub selected_sources: usize,
    pub hypotheses: usize,
    /// Dreams routed to a memory belief proposal.
    pub memory_dreams: usize,
    /// Dreams that produced nothing actionable.
    pub no_op_dreams: usize,
    pub memory_submitted: usize,
    pub memory_activated: usize,
    /// Dreams skipped because a current belief already derives from exactly
    /// that recombination.
    pub already_dreamt: usize,
    /// Proposals the kernel had already activated under the same
    /// idempotency key.
    pub already_activated: usize,
    pub self_revisions_planned: usize,
    pub self_submitted: usize,
    pub self_activated: usize,
    /// Self applications undone by an automatic rollback correction.
    pub self_rollbacks: usize,
    /// Continuity comparisons that regressed (or broke the floor).
    pub continuity_regressions: usize,
    /// (proposal id, reason code) for every kernel rejection.
    pub rejected: Vec<(String, String)>,
    /// The writer epoch the cycle claimed, if any proposal was submitted.
    pub writer_epoch: Option<u64>,
}

/// Select current episodic records and pair them into deterministic dreams.
///
/// Planning is a read-only decision: the same store state always produces the
/// same pairs in the same order. Beliefs (including earlier dream beliefs) are
/// never sources, so dreams do not feed on themselves.
pub fn plan_dreams(
    runtime: &Runtime,
    policy: &DreamPolicyV0,
) -> Result<Vec<DreamPlan>, RuntimeError> {
    let memories = MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .limited(policy.scan_limit),
    )?;
    let now = runtime.now();
    let mut episodes: Vec<&StateRecord> = memories
        .iter()
        .map(|memory| &memory.record)
        .filter(|record| record.is_valid_at(now))
        .filter(|record| record.kind != "belief")
        .filter(|record| record.payload.get("text").is_some_and(|t| t.is_string()))
        .collect();
    // Canonical order: sort by record id, so the plan is independent of
    // retrieval order.
    episodes.sort_by(|a, b| a.state_record_id.cmp(&b.state_record_id));

    let mut plans = Vec::new();
    for pair in episodes.chunks(2) {
        if pair.len() < 2 {
            break;
        }
        let (first, second) = (pair[0], pair[1]);
        let text_of = |record: &StateRecord| {
            record
                .payload
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let (text_a, text_b) = (text_of(first), text_of(second));
        let predicted = tokens(&text_a);
        let observed = tokens(&text_b);
        let (reconsolidation, error) = policy
            .reconsolidation
            .decide_from_tokens(&predicted, &observed);
        let contradiction: Vec<String> = observed
            .difference(&predicted)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .collect();
        // The verdict follows the reconsolidation axis: an update is a
        // supported consolidation, differentiation is a contradiction, and
        // without shared tokens nothing in the store can speak to it.
        let (verdict, route) = match reconsolidation {
            ReconsolidationDecision::Update => (ConsistencyVerdict::Supported, DreamRoute::Memory),
            ReconsolidationDecision::Differentiate => {
                (ConsistencyVerdict::Contradicted, DreamRoute::NoOp)
            }
            ReconsolidationDecision::Unrelated => {
                (ConsistencyVerdict::Unverifiable, DreamRoute::NoOp)
            }
        };

        // Provenance digests the content, not just the ids: a recombination of
        // different texts must not inherit an earlier dream's idempotency key.
        let recombination_digest = kamimusuhi_core::digest::json_digest(&serde_json::json!({
            "sources": [
                { "id": first.state_record_id.to_string(), "text": text_a },
                { "id": second.state_record_id.to_string(), "text": text_b },
            ],
        }));
        // Root evidence: what the sources themselves observed, deduplicated in
        // canonical order. The derivation carries no evidence by rule.
        let mut roots: Vec<EvidenceId> = first
            .evidence_refs
            .iter()
            .chain(second.evidence_refs.iter())
            .copied()
            .collect();
        roots.sort();
        roots.dedup();

        let sources = vec![first.state_record_id, second.state_record_id];
        let hypothesis = DreamHypothesis {
            id: format!("dream/{recombination_digest}"),
            provenance: DreamProvenance::new(sources.clone(), roots, recombination_digest.clone()),
            // A dream is about a subject only when both sources agree on it.
            subject_key: if first.subject_key == second.subject_key {
                first.subject_key.clone()
            } else {
                None
            },
            predicted: predicted.into_iter().collect(),
            contradiction,
            contradiction_magnitude: error,
            reconsolidation,
            verdict,
            route,
        };
        let subject_key = hypothesis.subject_key.clone();
        plans.push(DreamPlan {
            hypothesis,
            sources,
            subject_key,
        });
        if plans.len() >= policy.max_dreams_per_cycle {
            break;
        }
    }
    Ok(plans)
}

/// Run one default-policy dream cycle.
pub fn run_dream_cycle(runtime: &Runtime) -> Result<DreamCycleReport, RuntimeError> {
    run_dream_cycle_with(runtime, &DreamPolicyV0::default())
}

/// Run one dream cycle with an explicit policy.
pub fn run_dream_cycle_with(
    runtime: &Runtime,
    policy: &DreamPolicyV0,
) -> Result<DreamCycleReport, RuntimeError> {
    // Dream owns the process exactly like sleep: an in-flight turn or
    // writeback means this is not dream time. Fail closed rather than queue a
    // canonical write behind a live turn.
    let _exclusive_lease = runtime.try_lock_identity_exclusive()?;
    let _writer_lock = runtime.lock_writer()?;
    runtime.ensure_identity()?;

    let mut report = DreamCycleReport::default();

    // Planning happens before any writer claim: it is a read-only decision.
    let plans = plan_dreams(runtime, policy)?;
    report.selected_sources = plans.len().saturating_mul(2);
    report.hypotheses = plans.len();
    report.memory_dreams = plans
        .iter()
        .filter(|plan| plan.hypothesis.route == DreamRoute::Memory)
        .count();
    report.no_op_dreams = plans
        .iter()
        .filter(|plan| plan.hypothesis.route == DreamRoute::NoOp)
        .count();

    // The self lane is driven by contradiction: tokens the contradicted
    // recombinations surfaced are what a current self value must answer to.
    let contradiction_pool: BTreeSet<String> = plans
        .iter()
        .filter(|plan| plan.hypothesis.reconsolidation == ReconsolidationDecision::Differentiate)
        .flat_map(|plan| plan.hypothesis.contradiction.iter().cloned())
        .collect();

    // The "before" half of the continuity suite, read before anything is
    // proposed. An absent ledger means no self revision is planned — the
    // kernel would fail closed on the proposal anyway.
    let history_before = runtime
        .store()
        .policy_history(runtime.individual_id())?
        .unwrap_or_default();
    let self_revision = plan_self_revision(&history_before, &contradiction_pool);

    report.self_revisions_planned = usize::from(self_revision.is_some());
    if report.memory_dreams == 0 && self_revision.is_none() {
        // Nothing to do and nothing to defend: a cycle without a plan writes
        // nothing at all.
        record_cycle(runtime, &report);
        return Ok(report);
    }

    // Narrate the dream's verification into canonical evidence once, before
    // any submission: memory beliefs carry no evidence by rule, and a self
    // revision cites exactly this internal reflection. The narration links
    // back to the sources' root evidence so lineage reads both ways.
    let mut roots: Vec<EvidenceId> = plans
        .iter()
        .flat_map(|plan| plan.hypothesis.provenance.root_evidence_ids.iter().copied())
        .collect();
    roots.sort();
    roots.dedup();
    let links: Vec<(EvidenceId, EvidenceRelation)> = roots
        .iter()
        .map(|root| (*root, EvidenceRelation::DerivedFrom))
        .collect();
    let reflection = narrate(
        runtime,
        None,
        None,
        EvidenceKind::Reflection,
        OriginClass::Inferred,
        serde_json::json!({
            "event": "dream",
            "hypotheses": plans.iter().map(|plan| serde_json::json!({
                "id": plan.hypothesis.id,
                "verdict": plan.hypothesis.verdict,
                "route": plan.hypothesis.route,
                "reconsolidation": plan.hypothesis.reconsolidation,
                "sources": plan.sources.iter().map(ToString::to_string)
                    .collect::<Vec<_>>(),
                "contradiction_magnitude": plan.hypothesis.contradiction_magnitude,
            })).collect::<Vec<_>>(),
            "contradiction_tokens": contradiction_pool.iter().cloned()
                .collect::<Vec<_>>(),
        }),
        "dream",
        &links,
    )?;

    let mut cached_writer = None;

    // Memory lane: every routed dream leaves as a typed derive proposal. A
    // pair that a current belief already recombines is skipped — re-planning
    // it would only produce the same belief again under a head the kernel
    // has already moved past.
    for plan in plans
        .iter()
        .filter(|plan| plan.hypothesis.route == DreamRoute::Memory)
    {
        if pair_is_dreamt(runtime.store(), &plan.sources)? {
            report.already_dreamt += 1;
            continue;
        }
        let writer = ensure_writer(runtime, &mut cached_writer)?;
        if report.writer_epoch.is_none() {
            report.writer_epoch = Some(writer.writer_epoch.0);
        }
        let proposal = dream_memory_proposal(runtime, writer, plan)?;
        report.memory_submitted += 1;
        runtime.trace().record_with(
            TraceEventKind::MutationProposed,
            TraceCorrelation {
                proposal_id: Some(proposal.proposal_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "domain": proposal.domain,
                "operation": proposal.operation,
                "origin_class": proposal.origin_class,
                "lane": "dream",
            }),
        );
        let outcome = runtime.kernel().submit(&proposal)?;
        match outcome {
            kamimusuhi_core::continuity::ActivationOutcome::Activated(_) => {
                report.memory_activated += 1;
            }
            kamimusuhi_core::continuity::ActivationOutcome::AlreadyActivated(_) => {
                report.already_activated += 1;
            }
            kamimusuhi_core::continuity::ActivationOutcome::Rejected(decision) => {
                report.rejected.push((
                    proposal.proposal_id.to_string(),
                    decision.reason_code.as_str().to_owned(),
                ));
            }
        }
    }

    // Self lane: one bounded, audited, continuity-guarded revision per cycle.
    if let Some(revision) = self_revision {
        let writer = ensure_writer(runtime, &mut cached_writer)?;
        if report.writer_epoch.is_none() {
            report.writer_epoch = Some(writer.writer_epoch.0);
        }
        let proposal = self_revision_proposal(runtime, writer, reflection, &revision)?;
        report.self_submitted += 1;
        runtime.trace().record_with(
            TraceEventKind::MutationProposed,
            TraceCorrelation {
                proposal_id: Some(proposal.proposal_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "domain": proposal.domain,
                "operation": proposal.operation,
                "origin_class": proposal.origin_class,
                "lane": "dream",
            }),
        );
        let outcome = runtime.kernel().submit(&proposal)?;
        match outcome {
            kamimusuhi_core::continuity::ActivationOutcome::Activated(_) => {
                report.self_activated += 1;
                // The continuity suite: the scenario is seeded from the
                // pre-change view, so any assertion the revision broke is
                // caught — and an automatic rollback restores it.
                if let Some(history_after) =
                    continuity_regression(runtime, policy, &history_before)?
                    && let Some(regression) = Regression::from_revision(&history_after, &revision)
                {
                    report.continuity_regressions += 1;
                    let rollback_writer = ensure_writer(runtime, &mut cached_writer)?;
                    let rollback =
                        rollback_proposal(runtime, rollback_writer, reflection, &regression)?;
                    runtime.trace().record_with(
                        TraceEventKind::MutationProposed,
                        TraceCorrelation {
                            proposal_id: Some(rollback.proposal_id),
                            ..TraceCorrelation::default()
                        },
                        serde_json::json!({
                            "domain": rollback.domain,
                            "operation": rollback.operation,
                            "origin_class": rollback.origin_class,
                            "lane": "dream-rollback",
                        }),
                    );
                    match runtime.kernel().submit(&rollback)? {
                        kamimusuhi_core::continuity::ActivationOutcome::Activated(_) => {
                            report.self_rollbacks += 1;
                        }
                        kamimusuhi_core::continuity::ActivationOutcome::AlreadyActivated(_) => {
                            report.already_activated += 1;
                        }
                        kamimusuhi_core::continuity::ActivationOutcome::Rejected(decision) => {
                            report.rejected.push((
                                rollback.proposal_id.to_string(),
                                decision.reason_code.as_str().to_owned(),
                            ));
                        }
                    }
                }
            }
            kamimusuhi_core::continuity::ActivationOutcome::AlreadyActivated(_) => {
                report.already_activated += 1;
            }
            kamimusuhi_core::continuity::ActivationOutcome::Rejected(decision) => {
                report.rejected.push((
                    proposal.proposal_id.to_string(),
                    decision.reason_code.as_str().to_owned(),
                ));
            }
        }
    }

    record_cycle(runtime, &report);
    Ok(report)
}

/// Whether a current belief already derives from exactly `sources` under the
/// recombination rule — the same check sleep's replay makes for
/// consolidations, so a dream never re-proposes its own recombination. The
/// kernel's idempotency payload includes the head it was built on, so a
/// re-proposal after the head moved would only ever be rejected, not deduped.
fn pair_is_dreamt(
    store: &kamimusuhi_store_sqlite::SqliteStore,
    sources: &[MemoryId],
) -> Result<bool, RuntimeError> {
    let wanted: BTreeSet<MemoryId> = sources.iter().copied().collect();
    for candidate in store.downstream_beliefs(sources)? {
        let Some(facts) = store.state_facts(candidate)? else {
            continue;
        };
        if !facts.lifecycle_state.is_current() {
            continue;
        }
        let edges = store.derivations_of(candidate)?;
        if !edges
            .iter()
            .any(|edge| edge.rule == DerivationRule::Recombination)
        {
            continue;
        }
        let direct: BTreeSet<MemoryId> = edges
            .iter()
            .map(|edge| edge.upstream_state_record_id)
            .collect();
        if direct == wanted {
            return Ok(true);
        }
    }
    Ok(false)
}

fn record_cycle(runtime: &Runtime, report: &DreamCycleReport) {
    runtime.trace().record_with(
        TraceEventKind::DreamCycle,
        TraceCorrelation::default(),
        serde_json::to_value(report).unwrap_or_default(),
    );
}

/// Whether the just-applied self revision regressed the seeded continuity
/// scenario. Returns the post-change ledger so the rollback can name both the
/// current record and the prior value it restores.
fn continuity_regression(
    runtime: &Runtime,
    policy: &DreamPolicyV0,
    history_before: &kamimusuhi_core::self_model::PolicyHistory,
) -> Result<Option<kamimusuhi_core::self_model::PolicyHistory>, RuntimeError> {
    let history_after = runtime
        .store()
        .policy_history(runtime.individual_id())?
        .unwrap_or_default();
    let view_before = SelfModelView::from_entries(&history_before.self_entries);
    let view_after = SelfModelView::from_entries(&history_after.self_entries);
    let scenario = seeded_scenario(
        &view_before,
        "dream-cycle",
        0,
        policy.identity_assertions,
        policy.value_assertions,
    );
    let before = evaluate_continuity(&view_before, &scenario);
    let after = evaluate_continuity(&view_after, &scenario);
    let comparison = ContinuityComparison { before, after };
    if comparison.regressed() || policy.continuity_floor.broken(&after) {
        return Ok(Some(history_after));
    }
    Ok(None)
}

/// A planned autonomous self-model revision.
#[derive(Debug, Clone, PartialEq)]
struct SelfRevision {
    field: String,
    key: Option<String>,
    /// The current value the revision departs from.
    prior_value: serde_json::Value,
    /// The revised value.
    new_value: serde_json::Value,
    /// The state record holding `prior_value` (the rollback's restore target).
    prior_state_record_id: MemoryId,
    /// The contradicted items the revision removes.
    removed: Vec<String>,
}

/// Plan at most one self revision from the contradiction pool: remove
/// contradicted items from a revisable list-valued self field. Removal only —
/// a dream never invents content for the self model — and identity is never
/// touched.
fn plan_self_revision(
    history: &kamimusuhi_core::self_model::PolicyHistory,
    pool: &BTreeSet<String>,
) -> Option<SelfRevision> {
    if pool.is_empty() {
        return None;
    }
    for entry in &history.self_entries {
        if entry.rollback || !SELF_REVISABLE_FIELDS.contains(&entry.field.as_str()) {
            continue;
        }
        let Some(items) = entry.value.as_array() else {
            continue;
        };
        let (kept, removed): (Vec<serde_json::Value>, Vec<String>) = {
            let (kept, removed): (Vec<_>, Vec<_>) = items
                .iter()
                .map(|item| {
                    let text = item.as_str().map(str::to_owned);
                    (
                        item.clone(),
                        text.filter(|text| !tokens(text).is_disjoint(pool)),
                    )
                })
                .partition(|(_, contradicted)| contradicted.is_none());
            (
                kept.into_iter().map(|(item, _)| item).collect(),
                removed.into_iter().filter_map(|(_, text)| text).collect(),
            )
        };
        if removed.is_empty() {
            continue;
        }
        let new_value = serde_json::Value::Array(kept);
        let magnitude = change_magnitude(Some(&entry.value), &new_value);
        if magnitude == 0 {
            continue;
        }
        return Some(SelfRevision {
            field: entry.field.clone(),
            key: entry.key.clone(),
            prior_value: entry.value.clone(),
            new_value,
            prior_state_record_id: entry.state_record_id,
            removed,
        });
    }
    None
}

/// The typed dream memory belief proposal for one recombination.
fn dream_memory_proposal(
    runtime: &Runtime,
    writer: kamimusuhi_core::continuity::WriterIdentity,
    plan: &DreamPlan,
) -> Result<MutationProposal, RuntimeError> {
    let head = runtime.head()?;
    let derivation = DerivationProvenance {
        rule: DerivationRule::Recombination,
        upstream_state_record_ids: plan.sources.clone(),
    };
    // The candidate states only what was recombined and that a dream produced
    // it; the permanent internal label is part of the payload, and the
    // meaning lives in the derivation edges.
    let candidate = serde_json::json!({
        "summary": format!(
            "dream recombination of {} episodic records",
            plan.sources.len()
        ),
        "internal_generated": true,
        "origin_class": "dream",
        "via": "dream",
    });
    Ok(MutationProposal {
        proposal_id: ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Derive,
        subject_key: plan.subject_key.clone(),
        candidate,
        expected_head: head.expected(),
        evidence_refs: Vec::new(),
        supersedes: None,
        origin_class: OriginClass::Dream,
        derivation: Some(derivation),
        requested_by: writer,
        policy_version: SelfMutationPolicyV1::VERSION,
        // Idempotent per recombination content, not per cycle.
        idempotency_key: format!(
            "dream/recombination/{}",
            plan.hypothesis.provenance.recombination_digest
        ),
        created_at: runtime.now(),
    })
}

/// The typed autonomous self-revision proposal.
fn self_revision_proposal(
    runtime: &Runtime,
    writer: kamimusuhi_core::continuity::WriterIdentity,
    reflection: EvidenceId,
    revision: &SelfRevision,
) -> Result<MutationProposal, RuntimeError> {
    let head = runtime.head()?;
    let candidate_value = SelfModelCandidate {
        schema: SELF_MODEL_SCHEMA.to_owned(),
        field: revision.field.clone(),
        key: revision.key.clone(),
        value: revision.new_value.clone(),
        confidence: None,
        magnitude: change_magnitude(Some(&revision.prior_value), &revision.new_value),
        internal_generated: true,
        origin: SELF_INTERNAL_ORIGIN.to_owned(),
        rollback: false,
        restored_state_record_id: None,
        reason: format!(
            "dream value-consistency: {} contradicted item(s) removed after \
             reconsolidation of current episodes",
            revision.removed.len()
        ),
    }
    .to_value()
    .map_err(RuntimeError::Usage)?;
    Ok(MutationProposal {
        proposal_id: ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        domain: MutationDomain::SelfModel,
        // A revision is a correction of the current self value: only a
        // correction may supersede, and superseding keeps the chain a single
        // current entry per (field, key).
        operation: MutationOperation::Correction,
        subject_key: None,
        candidate: candidate_value,
        expected_head: head.expected(),
        evidence_refs: vec![reflection],
        supersedes: Some(revision.prior_state_record_id),
        derivation: None,
        origin_class: OriginClass::Dream,
        requested_by: writer,
        policy_version: SelfMutationPolicyV1::VERSION,
        // Idempotent per revised content.
        idempotency_key: format!(
            "dream/self-revision/{}",
            kamimusuhi_core::digest::json_digest(&serde_json::json!({
                "field": revision.field,
                "key": revision.key,
                "value": revision.new_value,
            }))
        ),
        created_at: runtime.now(),
    })
}

/// The typed rollback correction that restores the prior self value.
fn rollback_proposal(
    runtime: &Runtime,
    writer: kamimusuhi_core::continuity::WriterIdentity,
    reflection: EvidenceId,
    regression: &Regression,
) -> Result<MutationProposal, RuntimeError> {
    let head = runtime.head()?;
    let candidate_value = SelfModelCandidate {
        schema: SELF_MODEL_SCHEMA.to_owned(),
        field: regression.field.clone(),
        key: regression.key.clone(),
        value: regression.restored_value.clone(),
        confidence: None,
        magnitude: change_magnitude(Some(&regression.current_value), &regression.restored_value),
        internal_generated: true,
        origin: SELF_INTERNAL_ORIGIN.to_owned(),
        rollback: true,
        restored_state_record_id: Some(regression.restored_state_record_id),
        reason: "continuity regression detected by the seeded suite; prior self \
                 value restored"
            .to_owned(),
    }
    .to_value()
    .map_err(RuntimeError::Usage)?;
    Ok(MutationProposal {
        proposal_id: ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        domain: MutationDomain::SelfModel,
        operation: MutationOperation::Correction,
        subject_key: None,
        candidate: candidate_value,
        expected_head: head.expected(),
        evidence_refs: vec![reflection],
        supersedes: Some(regression.current_state_record_id),
        derivation: None,
        origin_class: OriginClass::Dream,
        requested_by: writer,
        policy_version: SelfMutationPolicyV1::VERSION,
        idempotency_key: format!(
            "dream/self-rollback/{}",
            kamimusuhi_core::digest::json_digest(&serde_json::json!({
                "supersedes": regression.current_state_record_id.to_string(),
                "restores": regression.restored_value,
            }))
        ),
        created_at: runtime.now(),
    })
}

/// What a rollback needs: the current (regressed) record and the prior value
/// it must be restored to.
struct Regression {
    field: String,
    key: Option<String>,
    current_state_record_id: MemoryId,
    current_value: serde_json::Value,
    restored_state_record_id: MemoryId,
    restored_value: serde_json::Value,
}

impl Regression {
    fn from_revision(
        history_after: &kamimusuhi_core::self_model::PolicyHistory,
        revision: &SelfRevision,
    ) -> Option<Self> {
        // The current record is the just-activated revision; the restored
        // value is the prior entry's value, and the restore target must be a
        // record the audit ledger saw applied.
        let current = history_after.self_entry(&revision.field, revision.key.as_deref())?;
        Some(Self {
            field: revision.field.clone(),
            key: revision.key.clone(),
            current_state_record_id: current.state_record_id,
            current_value: current.value.clone(),
            restored_state_record_id: revision.prior_state_record_id,
            restored_value: revision.prior_value.clone(),
        })
    }
}

// ---------------------------------------------------------------------------
// end of file
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisable_fields_exclude_identity() {
        assert!(!SELF_REVISABLE_FIELDS.contains(&"identity"));
    }
}

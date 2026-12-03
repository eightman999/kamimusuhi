//! Sleep-cycle replay promotion (phase-3 W13).
//!
//! Sleep is the offline half of the cognition loop: while no turn is being
//! written, the runtime measures how much unconsolidated experience has
//! accumulated, drains the derived utterance index, and promotes replay into
//! the belief layer. The experimental C0 replay evaluated parameter
//! candidates with a model; the sleep replay replaces that compute-dependent
//! loop with deterministic consolidation proposals:
//!
//! - every output is a typed `MutationOperation::Derive` proposal carrying
//!   `DerivationProvenance`, submitted through the ordinary
//!   proposal → policy → kernel commit path — never a direct state rewrite;
//! - it is offline: no model call, no network;
//! - it is deterministic and idempotent: the same store state plans the same
//!   groups in the same order, and a group that already has a current belief
//!   resting on exactly its upstream set is not proposed again;
//! - it respects the writer closure: the cycle takes the exclusive identity
//!   lease (fail-closed against in-flight turns and writeback), holds the
//!   directory writer lock, and lazily claims a fresh writer epoch so every
//!   older writer is fenced.
//!
//! The scheduler (`SleepPolicyV0`) is deterministic code, not a model: the
//! same metrics always produce the same triggers, and a cycle that finds
//! nothing to do writes nothing.

use std::collections::{BTreeMap, BTreeSet};

use kamimusuhi_core::belief::{DerivationProvenance, DerivationRule};
use kamimusuhi_core::c0::C0Error;
use kamimusuhi_core::evidence::EvidenceLookup;
use kamimusuhi_core::ids::{EvidenceId, MemoryId, ProposalId};
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository, StateLookup};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
};
use kamimusuhi_core::trace::{TraceCorrelation, TraceEventKind};
use serde::Serialize;

use crate::c0::ensure_writer;
use crate::config::PersonaBackendKind;
use crate::{Runtime, RuntimeError};

/// How many current episodic records on one subject count as fragmentation.
/// The minimum consolidation group is one larger than this, so a single
/// unpaired record is never promoted on its own.
pub const FRAGMENT_GROUP: usize = 2;

/// Deterministic sleep thresholds and bounds (policy v0).
///
/// Every field is a constant of the policy, not a judgement: given the same
/// [`SleepInputs`] the same triggers come out, on every machine, forever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SleepPolicyV0 {
    /// Sleep when at least this many current episodic records exist.
    pub min_episodic_volume: usize,
    /// Sleep when at least this many current claims rest on corrected
    /// (contradicted) root evidence.
    pub min_contradictions: usize,
    /// Sleep when at least this many subjects hold a fragmentation-sized
    /// group of records.
    pub min_fragmented_subjects: usize,
    /// A consolidation group needs at least this many upstream records.
    pub min_group_size: usize,
    /// At most this many upstream records are cited by one belief.
    pub max_upstream_per_belief: usize,
    /// At most this many consolidation proposals leave one cycle.
    pub max_beliefs_per_cycle: usize,
    /// At most this many current episodic records are scanned per measure.
    pub scan_limit: usize,
    /// At most this many index-sync batches run per cycle.
    pub max_index_batches: usize,
}

impl Default for SleepPolicyV0 {
    fn default() -> Self {
        Self {
            min_episodic_volume: 8,
            min_contradictions: 1,
            min_fragmented_subjects: 1,
            min_group_size: FRAGMENT_GROUP,
            max_upstream_per_belief: 8,
            max_beliefs_per_cycle: 16,
            scan_limit: 256,
            max_index_batches: 64,
        }
    }
}

/// Why the scheduler decided to sleep. Stable vocabulary for reports, traces
/// and the preregistered ON/OFF benefit test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepTrigger {
    /// Current episodic volume crossed the policy's floor.
    EpisodicVolume,
    /// Current claims rest on corrected root evidence.
    ContradictionLoad,
    /// Subjects hold fragmentation-sized record groups.
    Fragmentation,
    /// The derived utterance index is behind the canonical evidence.
    StaleIndex,
    /// Local compute is available and there is unconsolidated work; the
    /// heavier reflection organs may be scheduled in a later cycle.
    ComputeWindow,
}

impl SleepTrigger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EpisodicVolume => "episodic_volume",
            Self::ContradictionLoad => "contradiction_load",
            Self::Fragmentation => "fragmentation",
            Self::StaleIndex => "stale_index",
            Self::ComputeWindow => "compute_window",
        }
    }
}

/// What the scheduler measures. All numbers come from deterministic store
/// queries; nothing here is judged by a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SleepInputs {
    /// Current, still-valid episodic records (capped at the scan limit).
    pub episodic_volume: usize,
    /// Of those, how many rest on root evidence that a later record corrected.
    pub contradiction_load: usize,
    /// Subjects holding at least [`FRAGMENT_GROUP`] current records.
    pub fragmented_subjects: usize,
    /// Indexable utterances not yet in the derived utterance index.
    pub index_backlog: u64,
    /// Whether local compute is assumed available. A fake/in-process persona
    /// backend always is; a networked one is not assumed from offline code.
    pub compute_available: bool,
}

impl SleepInputs {
    /// Measure the runtime's sleep inputs. Read-only: measuring never writes.
    pub fn measure(runtime: &Runtime, scan_limit: usize) -> Result<Self, RuntimeError> {
        let memories = MemoryRepository::retrieve(
            runtime.store(),
            &MemoryQuery::current(runtime.individual_id())
                .in_domain(MutationDomain::Episodic)
                .limited(scan_limit),
        )?;
        let now = runtime.now();
        let memories: Vec<_> = memories
            .into_iter()
            .filter(|memory| memory.record.is_valid_at(now))
            .collect();

        let mut by_subject: BTreeMap<Option<String>, usize> = BTreeMap::new();
        for memory in &memories {
            *by_subject
                .entry(memory.record.subject_key.clone())
                .or_default() += 1;
        }
        let fragmented_subjects = by_subject
            .values()
            .filter(|count| **count >= FRAGMENT_GROUP)
            .count();

        // A contradiction is a current claim whose root evidence a later
        // record corrected (or that retention already removed). The claim
        // itself has not been superseded yet — that is exactly the backlog a
        // consolidation pass may not paper over.
        let roots: BTreeSet<EvidenceId> = memories
            .iter()
            .flat_map(|memory| memory.root_evidence.iter().copied())
            .collect();
        let facts = runtime
            .store()
            .facts(&roots.into_iter().collect::<Vec<_>>())?;
        let contradiction_load = memories
            .iter()
            .filter(|memory| {
                memory.root_evidence.iter().any(|root| {
                    facts
                        .get(*root)
                        .is_some_and(|facts| facts.is_corrected || facts.deleted)
                })
            })
            .count();

        let index_backlog = runtime
            .store()
            .utterance_index_backlog()
            .map_err(index_error)?;

        let compute_available =
            matches!(runtime.config().persona.backend, PersonaBackendKind::Fake);

        Ok(Self {
            episodic_volume: memories.len(),
            contradiction_load,
            fragmented_subjects,
            index_backlog,
            compute_available,
        })
    }
}

/// The scheduler's verdict for one set of inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SleepDecision {
    pub should_sleep: bool,
    pub triggers: Vec<SleepTrigger>,
}

impl SleepPolicyV0 {
    /// Pure and deterministic: the same inputs always produce the same
    /// decision, and an empty trigger list means a cycle writes nothing.
    pub fn decide(&self, inputs: &SleepInputs) -> SleepDecision {
        let mut triggers = Vec::new();
        if inputs.episodic_volume >= self.min_episodic_volume {
            triggers.push(SleepTrigger::EpisodicVolume);
        }
        if inputs.contradiction_load >= self.min_contradictions {
            triggers.push(SleepTrigger::ContradictionLoad);
        }
        if inputs.fragmented_subjects >= self.min_fragmented_subjects {
            triggers.push(SleepTrigger::Fragmentation);
        }
        if inputs.index_backlog > 0 {
            triggers.push(SleepTrigger::StaleIndex);
        }
        if inputs.compute_available && inputs.fragmented_subjects > 0 {
            triggers.push(SleepTrigger::ComputeWindow);
        }
        SleepDecision {
            should_sleep: !triggers.is_empty(),
            triggers,
        }
    }
}

/// One consolidation candidate: the current episodic records of one subject,
/// to be merged into a single belief under `rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayGroup {
    pub subject_key: Option<String>,
    pub rule: DerivationRule,
    pub upstream_state_record_ids: Vec<MemoryId>,
}

/// Plan the replay promotion groups from the current store state.
///
/// Deterministic: records are grouped and ordered by canonical keys (state
/// record id), so the same state always plans the same groups in the same
/// order. The plan is structural — it never reads payload text — and pure:
/// it does not consult the derivation graph, so a covered group still
/// appears here and [`run_sleep_cycle_with`] is the place that skips it
/// (counted as `already_consolidated`). The plan never reads payload text:
/// what qualifies a group is the store's structure, and a belief's content
/// stays in its derivation edges.
pub fn plan_replay(
    runtime: &Runtime,
    policy: &SleepPolicyV0,
) -> Result<Vec<ReplayGroup>, RuntimeError> {
    let memories = MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .limited(policy.scan_limit),
    )?;
    let now = runtime.now();
    let mut by_subject: BTreeMap<Option<String>, Vec<MemoryId>> = BTreeMap::new();
    for memory in memories {
        if !memory.record.is_valid_at(now) {
            continue;
        }
        // A belief is derived state, not raw experience: consolidations group
        // captures, and a belief never becomes the upstream of a further
        // consolidation (that would fold the same experience into a second
        // record every cycle).
        if memory.record.kind == "belief" {
            continue;
        }
        by_subject
            .entry(memory.record.subject_key)
            .or_default()
            .push(memory.record.state_record_id);
    }

    let mut groups = Vec::new();
    for (subject, mut ids) in by_subject {
        if ids.len() < policy.min_group_size {
            continue;
        }
        // Canonical order: sort by record id, so the plan is independent of
        // retrieval order.
        ids.sort();
        ids.dedup();
        let upstream: Vec<MemoryId> = ids
            .into_iter()
            .take(policy.max_upstream_per_belief)
            .collect();
        groups.push(ReplayGroup {
            subject_key: subject,
            rule: DerivationRule::Consolidation,
            upstream_state_record_ids: upstream,
        });
        if groups.len() >= policy.max_beliefs_per_cycle {
            break;
        }
    }
    Ok(groups)
}

/// Whether a current belief already derives from exactly `upstream` under the
/// same consolidation rule. `downstream_beliefs` answers transitively, so
/// each candidate's own edges are re-read: only a belief whose *direct*
/// upstream set equals the group's qualifies.
fn group_is_consolidated(
    store: &kamimusuhi_store_sqlite::SqliteStore,
    upstream: &[MemoryId],
) -> Result<bool, RuntimeError> {
    let wanted: BTreeSet<MemoryId> = upstream.iter().copied().collect();
    for candidate in store.downstream_beliefs(upstream)? {
        let Some(facts) = store.state_facts(candidate)? else {
            continue;
        };
        if !facts.lifecycle_state.is_current() {
            continue;
        }
        let direct: BTreeSet<MemoryId> = store
            .derivations_of(candidate)?
            .into_iter()
            .map(|edge| edge.upstream_state_record_id)
            .collect();
        if direct == wanted {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What one sleep cycle did. Counts, never content: a report that repeated
/// record payloads would leak them into logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SleepCycleReport {
    pub triggers: Vec<SleepTrigger>,
    pub measured: Option<SleepInputs>,
    /// Rows the derived utterance index caught up in this cycle.
    pub indexed_rows: u64,
    /// Groups the planner proposed.
    pub planned_groups: usize,
    /// Groups skipped because a covering belief already exists.
    pub already_consolidated: usize,
    pub submitted: usize,
    pub activated: usize,
    /// Proposals the kernel had already activated under the same
    /// idempotency key.
    pub already_activated: usize,
    /// (proposal id, reason code) for every kernel rejection.
    pub rejected: Vec<(String, String)>,
    /// The writer epoch the cycle claimed, if any proposal was submitted.
    pub writer_epoch: Option<u64>,
}

/// Run one default-policy sleep cycle.
pub fn run_sleep_cycle(runtime: &Runtime) -> Result<SleepCycleReport, RuntimeError> {
    run_sleep_cycle_with(runtime, &SleepPolicyV0::default(), None)
}

/// Run one sleep cycle with an explicit policy and, optionally, a
/// caller-supplied compute-availability override (e.g. an operator knows the
/// local organ is down). `None` keeps the measured default.
pub fn run_sleep_cycle_with(
    runtime: &Runtime,
    policy: &SleepPolicyV0,
    compute_available: Option<bool>,
) -> Result<SleepCycleReport, RuntimeError> {
    // Sleep owns the process: an in-flight turn or writeback means this is
    // not sleep time. Fail closed rather than queue a canonical write behind
    // a live turn.
    let _exclusive_lease = runtime.try_lock_identity_exclusive()?;
    // And the directory: no other process may claim the writer epoch or
    // commit while the cycle runs. Held until the report is returned.
    let _writer_lock = runtime.lock_writer()?;
    runtime.ensure_identity()?;

    let mut report = SleepCycleReport::default();
    let mut inputs = SleepInputs::measure(runtime, policy.scan_limit)?;
    if let Some(compute_available) = compute_available {
        inputs.compute_available = compute_available;
    }
    let decision = policy.decide(&inputs);
    report.triggers = decision.triggers.clone();
    report.measured = Some(inputs);
    if !decision.should_sleep {
        // Nothing to do and nothing to defend: a cycle without a trigger
        // writes nothing at all.
        return Ok(report);
    }

    // Derived-view maintenance: catch the utterance index up with the
    // canonical evidence. Bounded; whatever remains is next cycle's
    // stale-index signal.
    let mut batches = 0usize;
    while batches < policy.max_index_batches {
        let sync = runtime
            .store()
            .utterance_index_sync(1024)
            .map_err(index_error)?;
        report.indexed_rows += sync.indexed as u64;
        batches += 1;
        if !sync.pending {
            break;
        }
    }

    // Replay promotion. Planned before any writer claim so planning stays a
    // read-only decision, and submitted one by one through the kernel with a
    // fresh expected head each time.
    let groups = plan_replay(runtime, policy)?;
    report.planned_groups = groups.len();
    let mut planned: Vec<_> = Vec::new();
    for group in &groups {
        let upstream: BTreeSet<MemoryId> =
            group.upstream_state_record_ids.iter().copied().collect();
        if group_is_consolidated(runtime.store(), &group.upstream_state_record_ids)? {
            report.already_consolidated += 1;
            continue;
        }
        planned.push((group.clone(), upstream));
    }
    if planned.is_empty() {
        runtime.trace().record_with(
            TraceEventKind::SleepCycle,
            TraceCorrelation::default(),
            serde_json::to_value(&report).unwrap_or_default(),
        );
        return Ok(report);
    }

    let mut cached_writer = None;
    for (group, upstream) in planned {
        let writer = ensure_writer(runtime, &mut cached_writer)?;
        if report.writer_epoch.is_none() {
            report.writer_epoch = Some(writer.writer_epoch.0);
        }
        let proposal = replay_proposal(runtime, writer, &group, &upstream)?;
        report.submitted += 1;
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
                "lane": "sleep-replay",
            }),
        );
        let outcome = runtime.kernel().submit(&proposal)?;
        let mut activated = false;
        match outcome {
            kamimusuhi_core::continuity::ActivationOutcome::Activated(_) => {
                report.activated += 1;
                activated = true;
            }
            kamimusuhi_core::continuity::ActivationOutcome::AlreadyActivated(_) => {
                report.already_activated += 1;
            }
            kamimusuhi_core::continuity::ActivationOutcome::Rejected(d) => {
                report.rejected.push((
                    proposal.proposal_id.to_string(),
                    d.reason_code.as_str().to_owned(),
                ));
            }
        }
        runtime.trace().record_with(
            TraceEventKind::MutationDecided,
            TraceCorrelation {
                proposal_id: Some(proposal.proposal_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "activated": activated,
                "lane": "sleep-replay",
            }),
        );
    }

    runtime.trace().record_with(
        TraceEventKind::SleepCycle,
        TraceCorrelation::default(),
        serde_json::to_value(&report).unwrap_or_default(),
    );
    Ok(report)
}

/// The typed replay promotion proposal for one consolidation group.
///
/// Built here — never from model output — so everything a draft is not
/// allowed to decide (head, writer, policy version, idempotency) is
/// runtime-owned, exactly like the canonical draft path.
fn replay_proposal(
    runtime: &Runtime,
    writer: kamimusuhi_core::continuity::WriterIdentity,
    group: &ReplayGroup,
    upstream: &BTreeSet<MemoryId>,
) -> Result<MutationProposal, RuntimeError> {
    let head = runtime.head()?;
    let upstream: Vec<MemoryId> = upstream.iter().copied().collect();
    let derivation = DerivationProvenance {
        rule: group.rule,
        upstream_state_record_ids: upstream.clone(),
    };
    // The candidate adds no new claim of its own: its meaning lives in the
    // derivation edges, so the payload states only what was merged and that
    // sleep produced it. No private content is copied into a second record.
    let candidate = serde_json::json!({
        "summary": format!(
            "consolidated {} episodic records about {}",
            upstream.len(),
            group
                .subject_key
                .as_deref()
                .unwrap_or("(no subject)")
        ),
        "via": "sleep-replay",
    });
    let upstream_digest = kamimusuhi_core::digest::json_digest(&serde_json::json!({
        "subject": group.subject_key,
        "upstream": upstream,
    }));
    Ok(MutationProposal {
        proposal_id: ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Derive,
        subject_key: group.subject_key.clone(),
        candidate,
        expected_head: head.expected(),
        evidence_refs: Vec::new(),
        supersedes: None,
        origin_class: OriginClass::Replayed,
        derivation: Some(derivation),
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        // Idempotent per upstream set, not per cycle: re-planning the same
        // consolidation always lands on the same key, so the kernel — not a
        // runtime bookkeeping flag — is the duplicate firewall.
        idempotency_key: format!("sleep/consolidation/{upstream_digest}"),
        created_at: runtime.now(),
    })
}

fn index_error(error: C0Error) -> RuntimeError {
    RuntimeError::Usage(format!("utterance index maintenance failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(
        episodic_volume: usize,
        contradiction_load: usize,
        fragmented_subjects: usize,
        index_backlog: u64,
        compute_available: bool,
    ) -> SleepInputs {
        SleepInputs {
            episodic_volume,
            contradiction_load,
            fragmented_subjects,
            index_backlog,
            compute_available,
        }
    }

    #[test]
    fn the_scheduler_is_deterministic_and_empty_when_nothing_triggers() {
        let policy = SleepPolicyV0::default();
        let quiet = inputs(0, 0, 0, 0, false);
        let decision = policy.decide(&quiet);
        assert!(!decision.should_sleep);
        assert!(decision.triggers.is_empty());
        // The same inputs always produce the same decision.
        assert_eq!(policy.decide(&quiet), policy.decide(&quiet));
    }

    #[test]
    fn each_threshold_crossing_names_its_trigger() {
        let policy = SleepPolicyV0::default();
        let decision = policy.decide(&inputs(policy.min_episodic_volume, 0, 0, 0, false));
        assert_eq!(decision.triggers, vec![SleepTrigger::EpisodicVolume]);

        let decision = policy.decide(&inputs(0, policy.min_contradictions, 0, 0, false));
        assert_eq!(decision.triggers, vec![SleepTrigger::ContradictionLoad]);

        let decision = policy.decide(&inputs(0, 0, policy.min_fragmented_subjects, 0, false));
        assert_eq!(decision.triggers, vec![SleepTrigger::Fragmentation]);

        let decision = policy.decide(&inputs(0, 0, 0, 1, false));
        assert_eq!(decision.triggers, vec![SleepTrigger::StaleIndex]);

        // Compute alone is not a trigger: it needs unconsolidated work.
        let decision = policy.decide(&inputs(0, 0, 0, 0, true));
        assert!(!decision.should_sleep);
        let decision = policy.decide(&inputs(0, 0, 2, 0, true));
        assert!(decision.triggers.contains(&SleepTrigger::ComputeWindow));
    }

    #[test]
    fn sub_threshold_values_do_not_trigger() {
        let policy = SleepPolicyV0::default();
        let decision = policy.decide(&inputs(
            policy.min_episodic_volume - 1,
            policy.min_contradictions - 1,
            policy.min_fragmented_subjects - 1,
            0,
            false,
        ));
        assert!(!decision.should_sleep);
    }
}

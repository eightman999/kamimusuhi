//! C0 derived lane at runtime: the movable-head operative view, lexical
//! retrieval, proposal intake and the activation/rollback orchestration.
//!
//! Canonical state is untouched by everything in this module — activations
//! and rollbacks move only the derived lane's head, and every lifecycle
//! transition is *also* written into canonical evidence so the immutable
//! record narrates what the lane did.

pub mod chat;
pub mod eval;
pub mod reflection;
pub mod replay;

use std::collections::{BTreeMap, BTreeSet};

use kamimusuhi_core::c0::{
    Activation, ImprovementKind, ImprovementProposal, OperativeParams, OperativeView,
    ProposalStatus,
};
use kamimusuhi_core::continuity::WriterIdentity;
use kamimusuhi_core::evidence::{
    EvidenceFacts, EvidenceKind, EvidenceLookup, EvidenceRecord, EvidenceSource, EvidenceStore,
    NewEvidence, NewEvidenceLink, RetentionClass,
};
use kamimusuhi_core::ids::{
    C0ActivationId, C0ProposalId, EvidenceId, IndividualId, ProposalId, SessionId, TurnId,
};
use kamimusuhi_core::memory::{AttributedMemory, MemoryQuery, MemoryRepository};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationPolicyV0, MutationProposal, OriginClass, ProposalAttribution,
};
use kamimusuhi_core::persona::ProposalDraft;
use kamimusuhi_core::trace::{TraceCorrelation, TraceEventKind};
use kamimusuhi_store_sqlite::SqliteStore;
use kamimusuhi_store_sqlite::c0::C0NarratedError;
use serde::Serialize;

use crate::{Runtime, RuntimeError};

/// Upper bound on the episodic pool a turn reads. Both the lexical baseline
/// and the candidate pool score the same bounded snapshot.
pub(crate) const RECALL_EPISODIC_LIMIT: usize = 64;

#[cfg(test)]
thread_local! {
    static EPISODIC_POOL_FETCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EVIDENCE_POOL_FETCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FACT_BATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_episodic_pool_fetch() {
    EPISODIC_POOL_FETCHES.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn count_episodic_pool_fetch() {}

#[cfg(test)]
fn count_evidence_pool_fetch() {
    EVIDENCE_POOL_FETCHES.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn count_evidence_pool_fetch() {}

#[cfg(test)]
fn count_fact_batch() {
    FACT_BATCHES.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn count_fact_batch() {}

/// Store reads a recall prepass made, for the dedup regression test. Counts
/// are thread-local so parallel tests cannot disturb one another.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RecallTestCounters {
    pub episodic_pool_fetches: usize,
    pub evidence_pool_fetches: usize,
    pub fact_batches: usize,
}

#[cfg(test)]
pub(crate) fn recall_test_counters() -> RecallTestCounters {
    RecallTestCounters {
        episodic_pool_fetches: EPISODIC_POOL_FETCHES.with(std::cell::Cell::get),
        evidence_pool_fetches: EVIDENCE_POOL_FETCHES.with(std::cell::Cell::get),
        fact_batches: FACT_BATCHES.with(std::cell::Cell::get),
    }
}

#[cfg(test)]
pub(crate) fn reset_recall_test_counters() {
    EPISODIC_POOL_FETCHES.with(|count| count.set(0));
    EVIDENCE_POOL_FETCHES.with(|count| count.set(0));
    FACT_BATCHES.with(|count| count.set(0));
}

impl From<kamimusuhi_core::c0::C0Error> for RuntimeError {
    fn from(e: kamimusuhi_core::c0::C0Error) -> Self {
        match e {
            kamimusuhi_core::c0::C0Error::NothingToRollBack => {
                RuntimeError::Usage("no C0 activation to roll back".to_owned())
            }
            other => RuntimeError::Usage(format!("C0 lane: {other}")),
        }
    }
}

/// The derived-lane head position plus the view it selects.
#[derive(Debug, Clone, Default)]
pub struct Operative {
    pub activation_seq: u64,
    pub view: OperativeView,
}

/// Read the operative view in force. Head 0 = documented defaults, and the
/// defaults are part of the type, not an implicit runtime choice.
pub fn operative(runtime: &Runtime) -> Result<Operative, RuntimeError> {
    let (seq, view) = runtime.store().c0_view_with_head(runtime.individual_id())?;
    Ok(Operative {
        activation_seq: seq,
        view,
    })
}

// ---------------------------------------------------------------------------
// Lexical recall
// ---------------------------------------------------------------------------

/// Character-bigram coverage: |Q ∩ D| / |Q| over lowercase text with
/// whitespace removed. Deterministic, language-agnostic, adequate for both
/// Japanese and Latin text — bigrams give Japanese enough context that
/// single characters do not drown the match.
pub fn lexical_score(query: &str, text: &str) -> f64 {
    fn bigrams(s: &str) -> BTreeSet<(char, char)> {
        let normalized: Vec<char> = s
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        normalized.windows(2).map(|w| (w[0], w[1])).collect()
    }
    let query = bigrams(query);
    if query.is_empty() {
        return 0.0;
    }
    let doc = bigrams(text);
    let shared = query.intersection(&doc).count();
    shared as f64 / query.len() as f64
}

/// Durable memories for this turn: relationship records about the subject,
/// plus episodic records about the subject ranked by lexical overlap with
/// the current input. All scoping stays subject-bound — nothing cross-subject
/// enters a turn's context.
pub fn retrieve_memories(
    store: &SqliteStore,
    individual_id: IndividualId,
    subject: &str,
    query_text: &str,
    params: &kamimusuhi_core::c0::OperativeParams,
) -> Result<Vec<AttributedMemory>, RuntimeError> {
    let relationships = MemoryRepository::retrieve(
        store,
        &MemoryQuery::current(individual_id)
            .in_domain(MutationDomain::Relationship)
            .about(subject)
            .limited(params.retrieval.relationship_top_k),
    )?;

    // Episodic candidates: fetch a bounded pool, score in memory, keep the
    // ranked tail. Same input + same store state = same result.
    let pool = fetch_episodic_pool(store, individual_id, subject)?;
    let ranked: Vec<AttributedMemory> = rank_episodic(pool, query_text, params.retrieval.min_score)
        .into_iter()
        .take(params.retrieval.episodic_top_k)
        .map(|(_, memory)| memory)
        .collect();
    let mut memories = relationships;
    memories.extend(ranked);

    // Every citation check reads the same evidence facts. Warm them in one
    // batch per turn instead of resolving lineage record by record.
    let mut facts = FactCache::new();
    let source_refs: Vec<Vec<EvidenceId>> = memories
        .iter()
        .map(|memory| memory.record.evidence_refs.clone())
        .collect();
    facts.warm_sources(store, individual_id, &source_refs)?;
    Ok(memories
        .into_iter()
        .filter(|memory| facts.current_sources(individual_id, &memory.record.evidence_refs))
        .collect())
}

fn fetch_episodic_pool(
    store: &SqliteStore,
    individual_id: IndividualId,
    subject: &str,
) -> Result<Vec<AttributedMemory>, RuntimeError> {
    count_episodic_pool_fetch();
    Ok(MemoryRepository::retrieve(
        store,
        &MemoryQuery::current(individual_id)
            .in_domain(MutationDomain::Episodic)
            .about(subject)
            .limited(RECALL_EPISODIC_LIMIT),
    )?)
}

fn fetch_evidence_pool(
    store: &SqliteStore,
    individual_id: IndividualId,
    limit: usize,
) -> Result<Vec<EvidenceRecord>, RuntimeError> {
    count_evidence_pool_fetch();
    Ok(store.c0_evidence_pool(individual_id, limit)?)
}

/// Score an episodic pool against the query and rank it best-first. Highest
/// score first; ties break on creation time, then record id, for
/// determinism. Shared by [`retrieve_memories`] and the declared-path seed
/// selection, which must seed from the same records the lexical path picks.
pub fn rank_episodic(
    pool: Vec<AttributedMemory>,
    query_text: &str,
    min_score: f64,
) -> Vec<(f64, AttributedMemory)> {
    let mut scored: Vec<(f64, AttributedMemory)> = pool
        .into_iter()
        .map(|m| (lexical_score(query_text, &m.record.payload.to_string()), m))
        .filter(|(score, _)| *score >= min_score)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.1.record.created_at.cmp(&a.1.record.created_at))
            .then(b.1.record.state_record_id.cmp(&a.1.record.state_record_id))
    });
    scored
}

/// Rank an already-admitted evidence pool by lexical overlap.
fn rank_evidence(
    pool: Vec<EvidenceRecord>,
    source_id: &str,
    query_text: &str,
    params: &kamimusuhi_core::c0::OperativeParams,
    exclude: &BTreeSet<EvidenceId>,
) -> Vec<EvidenceRecord> {
    let mut scored: Vec<(f64, EvidenceRecord)> = pool
        .into_iter()
        .filter(|record| {
            matches!(
                record.kind,
                EvidenceKind::UserUtterance | EvidenceKind::AgentUtterance
            ) && record.source.source_id.as_deref() == Some(source_id)
                && !exclude.contains(&record.evidence_id)
        })
        .filter_map(|record| {
            let text = record.payload.get("text").and_then(|t| t.as_str())?;
            let score = lexical_score(query_text, text);
            (score >= params.retrieval.min_score).then_some((score, record))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.1.created_at.cmp(&a.1.created_at))
            .then(b.1.evidence_id.cmp(&a.1.evidence_id))
    });
    scored
        .into_iter()
        .take(params.retrieval.evidence_top_k)
        .map(|(_, record)| record)
        .collect()
}

/// Raw canonical utterances recalled by lexical match — older or outside the
/// visible history window, still first-party record. `exclude` holds ids
/// already presented this turn (current input, visible history).
pub fn recall_evidence(
    store: &SqliteStore,
    individual_id: IndividualId,
    source_id: &str,
    query_text: &str,
    params: &kamimusuhi_core::c0::OperativeParams,
    exclude: &BTreeSet<EvidenceId>,
) -> Result<Vec<EvidenceRecord>, RuntimeError> {
    if params.retrieval.evidence_top_k == 0 {
        return Ok(Vec::new());
    }
    let mut pool = fetch_evidence_pool(store, individual_id, params.retrieval.evidence_pool)?;
    let mut facts = FactCache::new();
    facts.retain_uncorrected_rooted(store, &mut pool)?;
    Ok(rank_evidence(pool, source_id, query_text, params, exclude))
}

/// Per-turn memo of evidence lineage. Recall reads the same records through
/// several lanes; resolving their facts once per turn keeps the read path
/// from re-walking the link graph for every record.
#[derive(Debug, Default)]
pub(crate) struct FactCache {
    facts: BTreeMap<EvidenceId, Option<EvidenceFacts>>,
}

impl FactCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Resolve every id not already cached in one store call. Missing records
    /// stay cached as absent, so a retry cannot resurrect them mid-turn.
    fn ensure(&mut self, store: &SqliteStore, ids: &[EvidenceId]) -> Result<(), RuntimeError> {
        let missing: Vec<EvidenceId> = ids
            .iter()
            .copied()
            .filter(|id| !self.facts.contains_key(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        count_fact_batch();
        let snapshot = store.facts(&missing)?;
        for id in missing {
            self.facts.insert(id, None);
        }
        for fact in snapshot.facts() {
            self.facts.insert(fact.evidence_id, Some(fact.clone()));
        }
        Ok(())
    }

    /// Warm the cache for a whole turn's direct citations and their roots in
    /// two batched reads, so per-record source checks become map lookups.
    /// Roots are only fetched for citations that already pass the direct gate
    /// — the same short-circuit [`crate::self_context::current_sources`] has.
    pub(crate) fn warm_sources(
        &mut self,
        store: &SqliteStore,
        individual: IndividualId,
        source_refs: &[Vec<EvidenceId>],
    ) -> Result<(), RuntimeError> {
        let direct: Vec<EvidenceId> = source_refs
            .iter()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.ensure(store, &direct)?;
        let roots: Vec<EvidenceId> = source_refs
            .iter()
            .filter(|refs| !refs.is_empty() && self.direct_sources_current(individual, refs))
            .flatten()
            .filter_map(|id| self.facts.get(id).and_then(Option::as_ref))
            .flat_map(|facts| facts.root_evidence.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.ensure(store, &roots)
    }

    /// Same admission rule as [`crate::self_context::current_sources`],
    /// evaluated against the warmed cache. Callers must warm `refs` (and their
    /// roots) first; an unwarmed id reads as absent, exactly like a missing
    /// record.
    pub(crate) fn current_sources(&self, individual: IndividualId, refs: &[EvidenceId]) -> bool {
        if refs.is_empty() {
            return false;
        }
        if !self.direct_sources_current(individual, refs) {
            return false;
        }
        let roots: BTreeSet<EvidenceId> = refs
            .iter()
            .filter_map(|id| self.facts.get(id).and_then(Option::as_ref))
            .flat_map(|facts| facts.root_evidence.iter().copied())
            .collect();
        roots.iter().all(|id| {
            self.facts
                .get(id)
                .and_then(Option::as_ref)
                .is_some_and(|facts| facts.individual_id == individual && !facts.is_corrected)
        })
    }

    fn direct_sources_current(&self, individual: IndividualId, refs: &[EvidenceId]) -> bool {
        refs.iter().all(|id| {
            self.facts
                .get(id)
                .and_then(Option::as_ref)
                .is_some_and(|facts| {
                    facts.individual_id == individual
                        && !facts.is_corrected
                        && !facts.root_evidence.is_empty()
                })
        })
    }

    /// Per-record convenience for a caller that discovers citations one at a
    /// time. The cache still prevents a repeated id from costing a read.
    pub(crate) fn current_sources_of(
        &mut self,
        store: &SqliteStore,
        individual: IndividualId,
        refs: &[EvidenceId],
    ) -> Result<bool, RuntimeError> {
        if refs.is_empty() {
            return Ok(false);
        }
        self.ensure(store, refs)?;
        if !self.direct_sources_current(individual, refs) {
            return Ok(false);
        }
        let roots: Vec<EvidenceId> = refs
            .iter()
            .filter_map(|id| self.facts.get(id).and_then(Option::as_ref))
            .flat_map(|facts| facts.root_evidence.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.ensure(store, &roots)?;
        Ok(self.current_sources(individual, refs))
    }

    /// Keep the uncorrected, rooted evidence records of a fetched pool.
    pub(crate) fn retain_uncorrected_rooted(
        &mut self,
        store: &SqliteStore,
        records: &mut Vec<EvidenceRecord>,
    ) -> Result<(), RuntimeError> {
        let ids: Vec<EvidenceId> = records.iter().map(|record| record.evidence_id).collect();
        self.ensure(store, &ids)?;
        records.retain(|record| self.is_uncorrected_rooted(record.evidence_id));
        Ok(())
    }

    pub(crate) fn is_uncorrected_rooted(&self, id: EvidenceId) -> bool {
        self.facts
            .get(&id)
            .and_then(Option::as_ref)
            .is_some_and(|facts| !facts.is_corrected && !facts.root_evidence.is_empty())
    }
}

/// The pools one dialogue turn's recall stages share: the lexical baseline,
/// the bounded candidate pool, and the evidence pool. Fetched once and reused
/// so [`crate::dialogue_recall::RecallPool::load`] never re-reads the same
/// records for a later stage.
#[derive(Debug)]
pub(crate) struct RecallInputs {
    pub baseline_memories: Vec<AttributedMemory>,
    pub baseline_evidence: Vec<EvidenceRecord>,
    pub episodic_pool: Vec<AttributedMemory>,
    pub evidence_pool: Vec<EvidenceRecord>,
}

/// Reorder a bounded subset only for the private local assistant. The model
/// sees no source identifiers and has no way to supply a new record. The
/// lexical winners have reserved space even in a busy conversation.
fn fusion_order(
    rank: &crate::dialogue::StatementRanker,
    pool: &[EvidenceRecord],
    lexical: &[EvidenceRecord],
    source_id: &str,
    query: &str,
    limit: usize,
    exclude: &BTreeSet<EvidenceId>,
) -> Option<Vec<EvidenceRecord>> {
    use kamimusuhi_statements::selector;
    if limit == 0 || pool.is_empty() {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut records = vec![];
    let mut texts = vec![];
    for candidate in lexical.iter().chain(pool) {
        if candidate.kind != EvidenceKind::UserUtterance
            || candidate.source.source_id.as_deref() != Some(source_id)
            || exclude.contains(&candidate.evidence_id)
            || !seen.insert(candidate.evidence_id)
        {
            continue;
        }
        let text = candidate.payload.get("text")?.as_str()?;
        texts.push(text.trim());
        records.push(candidate);
        if records.len() == selector::CAPACITY {
            break;
        }
    }
    if query.trim() == "/notes" {
        return Some(records.into_iter().take(limit).cloned().collect());
    }
    if !selector::eligible(query)
        || texts.is_empty()
        || texts.iter().any(|s| !kamimusuhi_statements::safe(s))
    {
        return None;
    }
    let k = limit.min(texts.len());
    let order = rank(query, &texts, k)?;
    let mut used = [false; selector::CAPACITY];
    if order.len() != k
        || order
            .iter()
            .any(|&i| i >= records.len() || std::mem::replace(&mut used[i], true))
    {
        return None;
    }
    Some(order.into_iter().map(|i| records[i].clone()).collect())
}

type StatementFilter<'a> = (
    fn(&mut Vec<EvidenceRecord>),
    &'a crate::dialogue::StatementRanker,
);

/// Build one turn's recall inputs from a single read of each pool.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recall_inputs(
    store: &SqliteStore,
    individual_id: IndividualId,
    subject: &str,
    source_id: &str,
    query: &str,
    params: &OperativeParams,
    exclude: &BTreeSet<EvidenceId>,
    facts: &mut FactCache,
    statement_filter: Option<StatementFilter<'_>>,
) -> Result<RecallInputs, RuntimeError> {
    let relationships = MemoryRepository::retrieve(
        store,
        &MemoryQuery::current(individual_id)
            .in_domain(MutationDomain::Relationship)
            .about(subject)
            .limited(params.retrieval.relationship_top_k),
    )?;
    // The same bounded pool feeds the ranked baseline and the candidate
    // pool. A disabled episodic lane needs neither.
    let raw_episodic = if params.retrieval.episodic_top_k == 0 {
        Vec::new()
    } else {
        fetch_episodic_pool(store, individual_id, subject)?
    };
    let ranked: Vec<AttributedMemory> =
        rank_episodic(raw_episodic.clone(), query, params.retrieval.min_score)
            .into_iter()
            .take(params.retrieval.episodic_top_k)
            .map(|(_, memory)| memory)
            .collect();

    // Warm every source the baseline and the full pool will ask about in two
    // batched reads; the per-record checks below are then pure lookups.
    let source_refs: Vec<Vec<EvidenceId>> = relationships
        .iter()
        .chain(ranked.iter())
        .chain(raw_episodic.iter())
        .map(|memory| memory.record.evidence_refs.clone())
        .collect();
    facts.warm_sources(store, individual_id, &source_refs)?;

    let mut baseline_memories = Vec::new();
    for memory in relationships.into_iter().chain(ranked) {
        if facts.current_sources(individual_id, &memory.record.evidence_refs) {
            baseline_memories.push(memory);
        }
    }
    let episodic_pool: Vec<AttributedMemory> = raw_episodic
        .into_iter()
        .filter(|memory| facts.current_sources(individual_id, &memory.record.evidence_refs))
        .collect();
    let mut evidence_pool =
        if params.retrieval.evidence_top_k == 0 || params.retrieval.evidence_pool == 0 {
            Vec::new()
        } else if statement_filter.is_some() {
            // Limit this lane by subject-bound conversational records. Interleaved
            // runtime events and unrelated conversations do not evict statements.
            store.recent_conversation(
                individual_id,
                source_id,
                params.retrieval.evidence_pool.min(128),
            )?
        } else {
            fetch_evidence_pool(store, individual_id, params.retrieval.evidence_pool)?
        };
    facts.retain_uncorrected_rooted(store, &mut evidence_pool)?;
    if let Some((project, _)) = statement_filter {
        project(&mut evidence_pool);
        evidence_pool.reverse();
    }
    let lexical = rank_evidence(evidence_pool.clone(), source_id, query, params, exclude);
    let baseline_evidence = statement_filter
        .and_then(|(_, rank)| {
            fusion_order(
                rank,
                &evidence_pool,
                &lexical,
                source_id,
                query,
                params.retrieval.evidence_top_k,
                exclude,
            )
        })
        .unwrap_or(lexical);
    Ok(RecallInputs {
        baseline_memories,
        baseline_evidence,
        episodic_pool,
        evidence_pool,
    })
}

// ---------------------------------------------------------------------------
// Full-text utterance index (derived)
// ---------------------------------------------------------------------------

/// How much a fresh utterance outranks an old one at equal match strength,
/// and how fast that edge fades (FIO: weight 0.35, 30-day half-life).
const INDEX_FRESHNESS_WEIGHT: f64 = 0.35;
const INDEX_FRESHNESS_HALF_LIFE_DAYS: f64 = 30.0;
/// A hit scoring below this share of the best hit is dropped (FIO: 0.25).
const INDEX_RELATIVE_FLOOR: f64 = 0.25;
/// Rows fetched per kept slot before freshness re-ranks them (FIO: 8×, ≥40).
const INDEX_FETCH_PER_SLOT: usize = 8;
const INDEX_FETCH_MIN: usize = 40;

/// Freshness-weighted match strength of one index hit. SQLite's `bm25()` is
/// negative and more negative for a better match, so its sign is flipped;
/// the freshness factor runs from `1 + weight` (just said) down to 1 (old).
pub fn utterance_index_score(bm25: f64, age_millis: i64) -> f64 {
    let days = age_millis.max(0) as f64 / 86_400_000.0;
    -bm25 * (1.0 + INDEX_FRESHNESS_WEIGHT * 0.5_f64.powf(days / INDEX_FRESHNESS_HALF_LIFE_DAYS))
}

/// Raw canonical utterances the derived full-text index matches for this
/// input — the lane that reaches past `evidence_pool`. Read-only: it uses
/// whatever is indexed and never syncs, so write-free callers stay
/// write-free.
///
/// The same admission rules as [`recall_evidence`] apply (uncorrected,
/// rooted, this source, not already presented this turn). Results are only
/// ever *candidates* for the relevance judge.
pub fn search_utterance_index(
    store: &SqliteStore,
    individual_id: IndividualId,
    source_id: &str,
    query_text: &str,
    params: &kamimusuhi_core::c0::OperativeParams,
    exclude: &BTreeSet<EvidenceId>,
    now: kamimusuhi_core::time::UtcTimestamp,
) -> Result<Vec<EvidenceRecord>, RuntimeError> {
    let mut facts = FactCache::new();
    search_utterance_index_cached(
        store,
        individual_id,
        source_id,
        query_text,
        params,
        exclude,
        now,
        &mut facts,
    )
}

/// [`search_utterance_index`] sharing the turn's [`FactCache`], so hits that
/// are already in the evidence pool cost no extra lineage read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_utterance_index_cached(
    store: &SqliteStore,
    individual_id: IndividualId,
    source_id: &str,
    query_text: &str,
    params: &kamimusuhi_core::c0::OperativeParams,
    exclude: &BTreeSet<EvidenceId>,
    now: kamimusuhi_core::time::UtcTimestamp,
    facts: &mut FactCache,
) -> Result<Vec<EvidenceRecord>, RuntimeError> {
    let top_k = params.retrieval.utterance_index_top_k;
    if top_k == 0 || params.retrieval.evidence_top_k == 0 {
        return Ok(Vec::new());
    }
    // Ids already on screen this turn can occupy the best ranks; fetch past
    // them so they do not starve the lane.
    let fetch = (top_k * INDEX_FETCH_PER_SLOT).max(INDEX_FETCH_MIN) + exclude.len().min(64);
    let hits = store.utterance_index_search(individual_id, source_id, query_text, fetch)?;
    let ids: Vec<EvidenceId> = hits.iter().map(|hit| hit.record.evidence_id).collect();
    facts.ensure(store, &ids)?;
    let mut scored: Vec<(f64, EvidenceRecord)> = hits
        .into_iter()
        .filter(|hit| {
            let record = &hit.record;
            facts.is_uncorrected_rooted(record.evidence_id)
                && matches!(
                    record.kind,
                    EvidenceKind::UserUtterance | EvidenceKind::AgentUtterance
                )
                && record.source.source_id.as_deref() == Some(source_id)
                && !exclude.contains(&record.evidence_id)
                && record.payload.get("text").is_some_and(|t| t.is_string())
        })
        .map(|hit| {
            let age = now.unix_millis() - hit.record.created_at.unix_millis();
            (utterance_index_score(hit.bm25, age), hit.record)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.1.created_at.cmp(&a.1.created_at))
            .then(b.1.evidence_id.cmp(&a.1.evidence_id))
    });
    let floor = scored
        .first()
        .map_or(0.0, |(best, _)| best * INDEX_RELATIVE_FLOOR);
    Ok(scored
        .into_iter()
        .filter(|(score, _)| *score >= floor)
        .take(top_k)
        .map(|(_, record)| record)
        .collect())
}

// ---------------------------------------------------------------------------
// Canonical draft submission (lazy writer claim)
// ---------------------------------------------------------------------------

/// The outcome of submitting one canonical draft.
#[derive(Debug)]
pub struct DraftOutcome {
    pub proposal_id: ProposalId,
    pub activated: bool,
    pub reason_code: String,
}

/// Lazily claim writer authority — only when a draft actually exists, so a
/// read-only conversation never takes the epoch. A cached identity is reused
/// only while it is still the current epoch: another process (a concurrent
/// turn, a reflection job) may have claimed since, and submitting under the
/// fenced epoch would reject the draft. Call with the writer lock held.
pub fn ensure_writer(
    runtime: &Runtime,
    cached: &mut Option<WriterIdentity>,
) -> Result<WriterIdentity, RuntimeError> {
    if let Some(writer) = cached
        && writer.writer_epoch == runtime.head()?.writer_epoch
    {
        return Ok(*writer);
    }
    let writer = runtime.claim_writer()?;
    *cached = Some(writer);
    Ok(writer)
}

/// Submit persona/reflector drafts to the Continuity Kernel. Each draft is
/// attributed here — head, writer, policy version — because those are the
/// parts a model is never allowed to decide. Idempotent per (session, turn,
/// draft index) key.
pub fn submit_drafts(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    cached_writer: &mut Option<WriterIdentity>,
    drafts: Vec<ProposalDraft>,
) -> Result<Vec<DraftOutcome>, RuntimeError> {
    submit_drafts_scoped(runtime, session_id, turn_id, cached_writer, drafts, None)
}

/// Reflection cycles have independent draft-index namespaces even outside a
/// dialogue session. The caller supplies a fresh host-owned cycle scope.
pub(crate) fn submit_reflection_drafts(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    cached_writer: &mut Option<WriterIdentity>,
    drafts: Vec<ProposalDraft>,
    cycle_scope: &str,
) -> Result<Vec<DraftOutcome>, RuntimeError> {
    submit_drafts_scoped(
        runtime,
        session_id,
        turn_id,
        cached_writer,
        drafts,
        Some(cycle_scope),
    )
}

fn submit_drafts_scoped(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    cached_writer: &mut Option<WriterIdentity>,
    drafts: Vec<ProposalDraft>,
    cycle_scope: Option<&str>,
) -> Result<Vec<DraftOutcome>, RuntimeError> {
    let _identity_lease = runtime.lock_identity()?;
    runtime.ensure_identity()?;
    let mut outcomes = Vec::new();
    if drafts.is_empty() {
        return Ok(outcomes);
    }
    // Claim and submit as one step with respect to other processes.
    let _lock = runtime.lock_writer()?;
    for (index, draft) in drafts.into_iter().enumerate() {
        if let Some(report) = crate::faithfulness::assess_draft(runtime, &draft)?
            && !report.is_faithful()
        {
            let proposal_id = ProposalId::generate(runtime.ids().as_ref());
            runtime.trace().record_with(
                TraceEventKind::MutationDecided,
                TraceCorrelation {
                    proposal_id: Some(proposal_id),
                    ..TraceCorrelation::default()
                },
                serde_json::json!({
                    "activated": false,
                    "reason_code": report.reason_code,
                    "faithfulness": report,
                }),
            );
            outcomes.push(DraftOutcome {
                proposal_id,
                activated: false,
                reason_code: report.reason_code.to_owned(),
            });
            continue;
        }
        let writer = ensure_writer(runtime, cached_writer)?;
        let head = runtime.head()?;
        let proposal = MutationProposal::from_draft(
            draft,
            ProposalAttribution {
                proposal_id: ProposalId::generate(runtime.ids().as_ref()),
                individual_id: runtime.individual_id(),
                expected_head: head.expected(),
                requested_by: writer,
                policy_version: MutationPolicyV0::VERSION,
                idempotency_key: format!(
                    "{}{}/{}/draft-{index}",
                    cycle_scope
                        .map(|scope| format!("{scope}/"))
                        .unwrap_or_default(),
                    session_id
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "no-session".to_owned()),
                    turn_id
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "no-turn".to_owned()),
                ),
                created_at: runtime.now(),
            },
        );
        runtime.trace().record_with(
            TraceEventKind::MutationProposed,
            TraceCorrelation {
                proposal_id: Some(proposal.proposal_id),
                evidence_id: proposal.evidence_refs.first().copied(),
                ..TraceCorrelation::default()
            },
            serde_json::json!({
                "domain": proposal.domain,
                "operation": proposal.operation,
                "origin_class": proposal.origin_class,
                "evidence_count": proposal.evidence_refs.len(),
            }),
        );
        let outcome = runtime.kernel().submit(&proposal)?;
        let activated = outcome.receipt().is_some();
        let reason_code = match &outcome {
            kamimusuhi_core::continuity::ActivationOutcome::Activated(_)
            | kamimusuhi_core::continuity::ActivationOutcome::AlreadyActivated(_) => {
                "accepted".to_owned()
            }
            kamimusuhi_core::continuity::ActivationOutcome::Rejected(d) => {
                d.reason_code.as_str().to_owned()
            }
        };
        runtime.trace().record_with(
            TraceEventKind::MutationDecided,
            TraceCorrelation {
                proposal_id: Some(proposal.proposal_id),
                ..TraceCorrelation::default()
            },
            serde_json::json!({ "reason_code": reason_code, "activated": activated }),
        );
        outcomes.push(DraftOutcome {
            proposal_id: proposal.proposal_id,
            activated,
            reason_code,
        });
    }
    Ok(outcomes)
}

// ---------------------------------------------------------------------------
// Canonical narration for derived-lane transitions
// ---------------------------------------------------------------------------

/// Append a canonical evidence record narrating a derived-lane event. The
/// lane's own tables hold the state; this is the immutable log that says it
/// happened. `links` attach lineage as (target, relation) pairs — the link's
/// `from` is always the new record itself.
#[allow(clippy::too_many_arguments)]
pub fn narrate(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    kind: EvidenceKind,
    origin_class: OriginClass,
    payload: serde_json::Value,
    source_id: &str,
    links: &[(EvidenceId, kamimusuhi_core::evidence::EvidenceRelation)],
) -> Result<EvidenceId, RuntimeError> {
    let record = narration(
        runtime,
        session_id,
        turn_id,
        kind,
        origin_class,
        payload,
        source_id,
    );
    let evidence_id = record.evidence_id;
    let stored = runtime.store().append(record)?;
    for (to, relation) in links {
        runtime.store().link(NewEvidenceLink {
            from_evidence_id: evidence_id,
            to_evidence_id: *to,
            relation: *relation,
        })?;
    }
    trace_narration(runtime, &stored);
    Ok(evidence_id)
}

/// The record [`narrate`] appends, built without writing it — so a lane
/// write can append it inside its own transaction (`*_narrated` store
/// methods) and the transition and its narration commit together.
fn narration(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    kind: EvidenceKind,
    origin_class: OriginClass,
    payload: serde_json::Value,
    source_id: &str,
) -> NewEvidence {
    let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
    let digest = kamimusuhi_core::digest::json_digest(&payload);
    NewEvidence {
        evidence_id,
        individual_id: runtime.individual_id(),
        session_id,
        turn_id,
        kind,
        origin_class,
        payload,
        source: EvidenceSource {
            source_id: Some(source_id.to_owned()),
            source_sequence: None,
            content_digest: Some(digest),
        },
        retention_class: RetentionClass::Standard,
    }
}

/// The trace event that follows a stored narration.
fn trace_narration(runtime: &Runtime, stored: &EvidenceRecord) {
    runtime.trace().record_with(
        TraceEventKind::EvidenceRecorded,
        TraceCorrelation {
            evidence_id: Some(stored.evidence_id),
            ..TraceCorrelation::default()
        },
        serde_json::json!({"kind": stored.kind, "content_digest": stored.source.content_digest}),
    );
}

impl From<C0NarratedError> for RuntimeError {
    fn from(e: C0NarratedError) -> Self {
        match e {
            C0NarratedError::Lane(e) => e.into(),
            C0NarratedError::Narration(e) => e.into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Proposal lifecycle in the derived lane
// ---------------------------------------------------------------------------

/// Intake for model-initiated parameter proposals — the resident `improve`
/// tool reaches this through `kamimusuhi-runtime propose`.
///
/// The closed vocabulary is checked *before* a row exists: an unknown key or
/// out-of-bounds value is refused to the caller with the same error intake
/// validation produces, so a model sees the bound rather than a stored
/// rejection. What passes is queued `pending` — the operator's gate
/// (`activate`) applies it; this path never applies anything itself.
pub fn propose_param(
    runtime: &Runtime,
    target: &str,
    proposed_value: serde_json::Value,
    expected_effect: Option<String>,
) -> Result<ImprovementProposal, RuntimeError> {
    OperativeParams::check(target, &proposed_value)?;
    let view = runtime.store().c0_view(runtime.individual_id())?;
    let kind = if target.starts_with("retrieval.") {
        ImprovementKind::RetrievalUpdate
    } else {
        ImprovementKind::PolicyUpdate
    };
    let proposal = ImprovementProposal {
        proposal_id: C0ProposalId::generate(runtime.ids().as_ref()),
        individual_id: runtime.individual_id(),
        kind,
        target: target.to_owned(),
        target_key: None,
        old_value: view.params.get(target),
        proposed_value,
        evidence_refs: Vec::new(),
        expected_effect,
        risk: None,
        confidence: None,
        status: ProposalStatus::Pending,
        rejection_reason: None,
        reflection_id: None,
        created_at: runtime.now(),
        decided_at: None,
        activation_seq: None,
    };
    // The proposal row and its intake narration commit together: a failed
    // narration leaves no pending proposal the canonical record never saw.
    let narrated = runtime.store().c0_insert_proposal_narrated(&proposal, || {
        narration(
            runtime,
            None,
            None,
            EvidenceKind::SystemEvent,
            OriginClass::Inferred,
            serde_json::json!({
                "event": "improvement_proposal",
                "proposal_id": proposal.proposal_id,
                "kind": proposal.kind,
                "target": proposal.target,
                "proposed_value": proposal.proposed_value,
                "via": "self-improve-tool",
            }),
            "self-improve-tool",
        )
    })?;
    let Some(stored) = narrated else {
        return Err(RuntimeError::Usage(format!(
            "proposal {} was already recorded",
            proposal.proposal_id
        )));
    };
    trace_narration(runtime, &stored);
    Ok(proposal)
}

/// Serializable proposal view for command output.
#[derive(Debug, Clone, Serialize)]
pub struct ProposalReport {
    pub proposal_id: C0ProposalId,
    pub kind: ImprovementKind,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    pub proposed_value: serde_json::Value,
    pub status: ProposalStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activation_seq: Option<u64>,
}

impl From<&ImprovementProposal> for ProposalReport {
    fn from(p: &ImprovementProposal) -> Self {
        Self {
            proposal_id: p.proposal_id,
            kind: p.kind,
            target: p.target.clone(),
            target_key: p.target_key.clone(),
            proposed_value: p.proposed_value.clone(),
            status: p.status,
            rejection_reason: p.rejection_reason.clone(),
            activation_seq: p.activation_seq,
        }
    }
}

/// Activate a pending proposal: apply it into a new activation and move the
/// head. The gate decision happens in the caller (`reflection`); by the time
/// this runs the proposal is *accepted*.
pub fn activate(
    runtime: &Runtime,
    proposal_id: C0ProposalId,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
) -> Result<Activation, RuntimeError> {
    let activation_id = C0ActivationId::generate(runtime.ids().as_ref());
    // The head move and its canonical narration are one transaction: a
    // failed narration leaves the proposal pending and the head unmoved, so
    // a retry applies it with both records.
    let (activation, stored) = runtime.store().c0_apply_activation_narrated(
        proposal_id,
        activation_id,
        runtime.now(),
        |activation| {
            narration(
                runtime,
                session_id,
                turn_id,
                EvidenceKind::SystemEvent,
                OriginClass::Inferred,
                serde_json::json!({
                    "event": "c0_activation_applied",
                    "activation_seq": activation.activation_seq,
                    "activation_id": activation_id,
                    "proposal_id": proposal_id,
                }),
                "c0-derived-lane",
            )
        },
    )?;
    trace_narration(runtime, &stored);
    runtime.trace().record_with(
        TraceEventKind::MutationDecided,
        TraceCorrelation::default(),
        serde_json::json!({
            "c0_activation_seq": activation.activation_seq,
            "proposal_id": proposal_id,
            "activated": true,
        }),
    );
    Ok(activation)
}

/// Move the derived-lane head back one activation. Canonical history is
/// untouched; the crossed activation keeps its row, marked rolled-back.
pub fn rollback(
    runtime: &Runtime,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
) -> Result<kamimusuhi_store_sqlite::c0::RollbackOutcome, RuntimeError> {
    // Same transaction as the head move; see `activate`.
    let (outcome, stored) = runtime.store().c0_rollback_narrated(
        runtime.individual_id(),
        runtime.now(),
        |outcome| {
            narration(
                runtime,
                session_id,
                turn_id,
                EvidenceKind::SystemEvent,
                OriginClass::Observed,
                serde_json::json!({
                    "event": "c0_rollback",
                    "rolled_back_seq": outcome.rolled_back_seq,
                    "restored_seq": outcome.restored_seq,
                    "proposal_id": outcome.proposal_id,
                }),
                "c0-derived-lane",
            )
        },
    )?;
    trace_narration(runtime, &stored);
    Ok(outcome)
}

#[cfg(test)]
mod utterance_index_tests {
    use super::utterance_index_score;

    const DAY: i64 = 86_400_000;

    #[test]
    fn score_flips_bm25_and_fades_freshness_with_a_thirty_day_half_life() {
        // Just said: the full freshness edge.
        assert!((utterance_index_score(-2.0, 0) - 2.0 * 1.35).abs() < 1e-9);
        // One half-life later the edge is halved; far in the past it is gone.
        assert!((utterance_index_score(-2.0, 30 * DAY) - 2.0 * 1.175).abs() < 1e-9);
        assert!((utterance_index_score(-2.0, 3_650 * DAY) - 2.0).abs() < 1e-6);
        // A better (more negative) bm25 always scores higher at equal age,
        // and a clock running backwards is treated as "just said".
        assert!(utterance_index_score(-3.0, DAY) > utterance_index_score(-2.0, DAY));
        assert_eq!(
            utterance_index_score(-2.0, -5 * DAY),
            utterance_index_score(-2.0, 0)
        );
        // A non-match (bm25 >= 0) can never pass the positive-score filter.
        assert!(utterance_index_score(0.0, 0) <= 0.0);
    }
}

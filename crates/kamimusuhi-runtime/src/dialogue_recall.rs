//! Bounded, read-only recall candidates for a dialogue turn.
//!
//! Relationship memory stays on the existing retrieval path. Episodic memory
//! and raw utterances may be judged for relevance, but retain their original
//! records and provenance. Nothing here promotes an utterance into a belief.

use std::collections::{BTreeMap, BTreeSet};

use kamimusuhi_core::c0::OperativeParams;
use kamimusuhi_core::evidence::{EvidenceKind, EvidenceRecord};
use kamimusuhi_core::ids::{EvidenceId, IndividualId, MemoryId};
use kamimusuhi_core::memory::{AttributedMemory, StateRecord};
use kamimusuhi_core::mutation::MutationDomain;
use kamimusuhi_core::time::UtcTimestamp;
use kamimusuhi_store_sqlite::SqliteStore;
use serde_json::{Value, json};

use crate::dialogue_recall_links::{
    DeclaredHit, DeclaredSelection, KNOT_MIN_IN_DEGREE, select_declared,
};
use crate::llm_jev::{ConversationError, RecallCandidate, RecallRelevance};
use crate::{RuntimeError, c0};

const EPISODIC_POOL_LIMIT: usize = c0::RECALL_EPISODIC_LIMIT;
const CANDIDATES_PER_DOMAIN: usize = 4;
const NEW_CANDIDATE_SLOTS: usize = 2;
/// Bound the complete serialized candidate content, never a truncated view.
const MAX_CANDIDATE_BYTES: usize = 4 * 1024;

#[derive(Debug)]
struct OfferedRecord<T> {
    id: String,
    content: Value,
    baseline: bool,
    record: T,
}

#[derive(Debug)]
struct RecallGroup<T> {
    baseline: Vec<(String, T)>,
    offered: Vec<OfferedRecord<T>>,
    top_k: usize,
}

/// What one turn's recall pass observed, surfaced for inspection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecallStats {
    /// In-scope records rejected because their declared `valid_to`/`valid_from`
    /// window does not cover the turn's `now`.
    pub expired_skipped: usize,
    /// Declared-path candidates offered through link traversal.
    pub link_hits: usize,
    /// Offered link-frame hits at least two distinct records point at —
    /// the FIO "knot" degree.
    pub knot_hits: usize,
    /// Declared-path candidates offered through shared tags.
    pub tag_hits: usize,
    /// Raw utterances offered through the derived full-text index — ones the
    /// bounded recent pool did not already offer.
    pub index_hits: usize,
    /// The index lane could not be read this turn. Recall proceeds without
    /// it: a derived index failing must never block a turn.
    pub index_unavailable: bool,
}

/// One turn's immutable retrieval snapshot. Provider answers refer only to
/// the IDs returned by [`Self::candidates`], not arbitrary store records.
#[derive(Debug)]
pub struct RecallPool {
    relationships: Vec<AttributedMemory>,
    episodic: RecallGroup<AttributedMemory>,
    evidence: RecallGroup<EvidenceRecord>,
    stats: RecallStats,
}

struct RecallScope<'a> {
    individual_id: IndividualId,
    subject: &'a str,
    source_id: &'a str,
    exclude: &'a BTreeSet<EvidenceId>,
    now: UtcTimestamp,
}

impl RecallScope<'_> {
    /// Individual/subject/lifecycle gates — everything but the declared
    /// validity window.
    fn in_scope(&self, record: &StateRecord) -> bool {
        record.individual_id == self.individual_id
            && record.subject_key.as_deref() == Some(self.subject)
            && record.lifecycle_state.is_current()
    }

    /// The scope plus the producer-declared validity window: a record whose
    /// `valid_to` has passed is treated as absent for this turn.
    fn admits_record(&self, record: &StateRecord) -> bool {
        self.in_scope(record) && record.is_valid_at(self.now)
    }

    fn admits_memory(&self, memory: &AttributedMemory) -> bool {
        self.admits_record(&memory.record)
    }

    fn admits_evidence(&self, record: &EvidenceRecord) -> bool {
        record.individual_id == self.individual_id
            && record.source.source_id.as_deref() == Some(self.source_id)
            && matches!(
                record.kind,
                EvidenceKind::UserUtterance | EvidenceKind::AgentUtterance
            )
            && !self.exclude.contains(&record.evidence_id)
            && record.payload.get("text").is_some_and(Value::is_string)
    }
}

/// The optional local Fusion ranker cites the user's statements only. Filter
/// before lexical top-k so repeated questions and generated paraphrases cannot
/// crowd the user's original or their correction out of the candidate set.
fn current_statements(records: &mut Vec<EvidenceRecord>) {
    records.retain(|record| record.kind == EvidenceKind::UserUtterance);
    let rows: Vec<_> = records
        .iter()
        .map(|r| r.payload.get("text").and_then(Value::as_str).unwrap_or(""))
        .collect();
    let mut active = kamimusuhi_statements::active(&rows).into_iter();
    records.retain(|_| active.next().unwrap_or(false));
}

/// Project only the operator's own text-chat statements from a short read
/// snapshot. Keep withdrawals in chronological order until after the lineage
/// filter. Return the latest input separately for write-receipt verification.
pub fn operator_statements(
    store: &SqliteStore,
    individual: IndividualId,
    subject: &str,
) -> Result<(Vec<EvidenceRecord>, Option<EvidenceRecord>), RuntimeError> {
    use kamimusuhi_core::{evidence::RetentionClass, mutation::OriginClass};
    let source = format!("text-chat:{subject}");
    let mut rows = store.recent_conversation(individual, &source, 128)?;
    rows.retain(|r| {
        r.kind == EvidenceKind::UserUtterance
            && r.origin_class == OriginClass::Reported
            && r.retention_class == RetentionClass::Standard
            && r.payload.get("text").is_some_and(Value::is_string)
    });
    c0::FactCache::new().retain_uncorrected_rooted(store, &mut rows)?;
    let latest = rows.last().cloned();
    current_statements(&mut rows);
    Ok((rows, latest))
}

impl RecallPool {
    /// Read the existing lexical baseline and a bounded, identically scoped
    /// pool. The additional records need no lexical overlap, so a paraphrase
    /// that the baseline misses can still reach the relevance judge.
    ///
    /// `now` gates producer-declared validity windows (`valid_from`/
    /// `valid_to`): a record whose window does not cover `now` is skipped and
    /// counted in [`RecallStats::expired_skipped`]. The declared-path
    /// selector expands the admissible pool through `links`/`tags`/usage
    /// into extra episodic candidates — judged, never injected directly.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        store: &SqliteStore,
        individual_id: IndividualId,
        subject: &str,
        source_id: &str,
        query: &str,
        params: &OperativeParams,
        exclude: &BTreeSet<EvidenceId>,
        now: UtcTimestamp,
    ) -> Result<Self, RuntimeError> {
        Self::load_for_dialogue(
            store,
            individual_id,
            subject,
            source_id,
            query,
            params,
            exclude,
            now,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_for_dialogue(
        store: &SqliteStore,
        individual_id: IndividualId,
        subject: &str,
        source_id: &str,
        query: &str,
        params: &OperativeParams,
        exclude: &BTreeSet<EvidenceId>,
        now: UtcTimestamp,
        ranker: Option<&crate::dialogue::StatementRanker>,
    ) -> Result<Self, RuntimeError> {
        let statements_only = ranker.is_some();
        // One read of each pool feeds every recall stage below. The fact
        // cache carries lineage across the baseline, pool admission, index
        // and declared-path checks for the whole turn.
        let mut facts = c0::FactCache::new();
        let c0::RecallInputs {
            baseline_memories,
            baseline_evidence,
            episodic_pool,
            evidence_pool,
        } = c0::recall_inputs(
            store,
            individual_id,
            subject,
            source_id,
            query,
            params,
            exclude,
            &mut facts,
            ranker.map(|rank| (current_statements as fn(&mut Vec<EvidenceRecord>), rank)),
        )?;
        // The full-text index reaches utterances the bounded pool no longer
        // holds. It is a derived projection, so a failure degrades to "no
        // extra candidates" instead of failing the turn.
        let (index_hits, index_unavailable) = match c0::search_utterance_index_cached(
            store,
            individual_id,
            source_id,
            query,
            params,
            exclude,
            now,
            &mut facts,
        ) {
            Ok(mut hits) => {
                if statements_only {
                    // Older index hits have no complete chronology here. Only admit
                    // statements whose corrections and withdrawals were checked.
                    let current: BTreeSet<_> =
                        evidence_pool.iter().map(|r| r.evidence_id).collect();
                    hits.retain(|record| current.contains(&record.evidence_id));
                }
                (hits, false)
            }
            Err(_) => (Vec::new(), true),
        };
        let scope = RecallScope {
            individual_id,
            subject,
            source_id,
            exclude,
            now,
        };
        // Declared-path expansion runs over the records this turn's scope
        // admits; `admits_record` keeps out-of-pool link targets inside the
        // same gates. The cache is behind a `RefCell` because the admission
        // closure is `Fn`: repeated citations still cost no extra read.
        let admissible: Vec<AttributedMemory> = episodic_pool
            .iter()
            .filter(|memory| scope.admits_memory(memory))
            .cloned()
            .collect();
        let facts = std::cell::RefCell::new(facts);
        let declared = select_declared(
            store,
            store,
            &admissible,
            |record| {
                scope.admits_record(record)
                    && facts
                        .borrow_mut()
                        .current_sources_of(store, individual_id, &record.evidence_refs)
                        .unwrap_or(false)
            },
            query,
            &params.retrieval,
            now,
        );
        Self::from_records(
            baseline_memories,
            baseline_evidence,
            episodic_pool,
            evidence_pool,
            index_hits,
            index_unavailable,
            &scope,
            params,
            declared,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_records(
        baseline_memories: Vec<AttributedMemory>,
        baseline_evidence: Vec<EvidenceRecord>,
        episodic_pool: Vec<AttributedMemory>,
        evidence_pool: Vec<EvidenceRecord>,
        index_hits: Vec<EvidenceRecord>,
        index_unavailable: bool,
        scope: &RecallScope<'_>,
        params: &OperativeParams,
        declared: DeclaredSelection,
    ) -> Result<Self, RuntimeError> {
        let mut seen_memories = BTreeSet::new();
        // Records in scope except for the declared validity window: they are
        // what `is_valid_at` filtered out, distinct from scope rejections.
        let mut expired = BTreeSet::new();
        let mut count_expired = |memory: &AttributedMemory| {
            if scope.in_scope(&memory.record) && !memory.record.is_valid_at(scope.now) {
                expired.insert(memory.record.state_record_id);
            }
        };
        let memories: Vec<_> = baseline_memories
            .into_iter()
            .filter(|memory| {
                count_expired(memory);
                scope.admits_memory(memory) && seen_memories.insert(memory.record.state_record_id)
            })
            .collect();
        let relationships: Vec<_> = memories
            .iter()
            .filter(|memory| memory.record.domain == MutationDomain::Relationship)
            .take(params.retrieval.relationship_top_k)
            .cloned()
            .collect();
        let relationship_ids: BTreeSet<_> = relationships
            .iter()
            .map(|memory| memory.record.state_record_id)
            .collect();
        let episodic_baseline: Vec<AttributedMemory> = memories
            .into_iter()
            .filter(|memory| memory.record.domain == MutationDomain::Episodic)
            .collect();
        let episodic_pool: Vec<AttributedMemory> = episodic_pool
            .into_iter()
            .take(EPISODIC_POOL_LIMIT)
            .filter(|memory| {
                count_expired(memory);
                scope.admits_memory(memory)
                    && memory.record.domain == MutationDomain::Episodic
                    && !relationship_ids.contains(&memory.record.state_record_id)
            })
            .collect();
        let baseline_evidence: Vec<EvidenceRecord> = baseline_evidence
            .into_iter()
            .filter(|record| scope.admits_evidence(record))
            .collect();
        let evidence_pool: Vec<EvidenceRecord> = evidence_pool
            .into_iter()
            .take(params.retrieval.evidence_pool)
            .filter(|record| scope.admits_evidence(record))
            .collect();
        // Declared-path hits are additional candidates beyond the regular
        // offer set. The via label rides inside the candidate content so the
        // judge — and the turn stats — can tell how each record arrived.
        let mut episodic = RecallGroup::build(
            episodic_baseline,
            episodic_pool,
            params.retrieval.episodic_top_k,
            |memory| format!("memory_{}", memory.record.state_record_id),
            |memory| {
                Ok(json!({
                    "source_type": "durable_episodic_memory",
                    "memory": memory,
                }))
            },
        )?;
        let declared_offer = |hits: Vec<DeclaredHit>,
                              episodic: &mut RecallGroup<AttributedMemory>|
         -> Result<usize, RuntimeError> {
            episodic.extend_offered(
                hits.into_iter().map(|hit| (hit.record, hit.via)).collect(),
                |memory| format!("memory_{}", memory.record.state_record_id),
                |memory, via| {
                    Ok(json!({
                        "source_type": match memory.record.domain {
                            MutationDomain::Episodic => "durable_episodic_memory",
                            _ => "durable_memory",
                        },
                        "via": via,
                        "memory": memory,
                    }))
                },
            )
        };
        // Knot count covers hits actually offered — dedup against the
        // baseline/pool inside `extend_offered` may have dropped some.
        let knot_ids: BTreeSet<MemoryId> = declared
            .link
            .iter()
            .filter(|hit| hit.in_degree >= KNOT_MIN_IN_DEGREE)
            .map(|hit| hit.record.record.state_record_id)
            .collect();
        let offered_before = episodic.offered.len();
        let link_hits = declared_offer(declared.link, &mut episodic)?;
        let knot_hits = episodic.offered[offered_before..]
            .iter()
            .filter(|offered| knot_ids.contains(&offered.record.record.state_record_id))
            .count();
        let tag_hits = declared_offer(declared.tag, &mut episodic)?;
        let speaker = |record: &EvidenceRecord| match record.kind {
            EvidenceKind::UserUtterance => "user",
            EvidenceKind::AgentUtterance => "assistant",
            _ => "unknown",
        };
        let mut evidence = RecallGroup::build(
            baseline_evidence,
            evidence_pool,
            params.retrieval.evidence_top_k,
            |record| format!("evidence_{}", record.evidence_id),
            |record| {
                Ok(json!({
                    "source_type": "raw_utterance",
                    "speaker": speaker(record),
                    "is_durable_belief": false,
                    "evidence": record,
                }))
            },
        )?;
        // Index hits are extra candidates beyond the regular offer set, like
        // the declared path: they never displace a baseline or pool
        // candidate, and the judge still decides what enters the workspace.
        let index_hits = if params.retrieval.evidence_top_k == 0 {
            0
        } else {
            evidence.extend_offered(
                index_hits
                    .into_iter()
                    .filter(|record| scope.admits_evidence(record))
                    .map(|record| (record, "utterance_index".to_owned()))
                    .collect(),
                |record| format!("evidence_{}", record.evidence_id),
                |record, via| {
                    Ok(json!({
                        "source_type": "raw_utterance",
                        "speaker": speaker(record),
                        "is_durable_belief": false,
                        "via": via,
                        "evidence": record,
                    }))
                },
            )?
        };
        Ok(Self {
            relationships,
            episodic,
            evidence,
            stats: RecallStats {
                expired_skipped: expired.len(),
                link_hits,
                knot_hits,
                tag_hits,
                index_hits,
                index_unavailable,
            },
        })
    }

    /// This turn's recall counters: expired skips and declared-path offers.
    pub fn stats(&self) -> RecallStats {
        self.stats
    }

    /// Existing retrieval, including records too large to send for judgment.
    pub fn baseline(&self) -> (Vec<AttributedMemory>, Vec<EvidenceRecord>) {
        let mut memories = self.relationships.clone();
        memories.extend(
            self.episodic
                .baseline
                .iter()
                .map(|(_, record)| record.clone()),
        );
        let evidence = self
            .evidence
            .baseline
            .iter()
            .map(|(_, record)| record.clone())
            .collect();
        (memories, evidence)
    }

    /// At most eight complete records, with up to two slots in each domain
    /// reserved for new candidates. Remaining slots prefer the baseline.
    /// Within each group, new records retain the store's newest-first order.
    pub fn candidates(&self) -> Vec<RecallCandidate> {
        self.episodic
            .offered
            .iter()
            .map(OfferedRecord::candidate)
            .chain(self.evidence.offered.iter().map(OfferedRecord::candidate))
            .collect()
    }

    /// Apply a complete, exact-ID response without changing any stored data.
    ///
    /// Each domain first reserves room for baseline records not sent to Jev
    /// (oversize or beyond the candidate budget). The remaining slots prefer
    /// `Relevant`, then baseline `Uncertain`, never new `Uncertain`. Thus a
    /// relevant newcomer may displace an uncertain *judged* baseline, but
    /// never an unjudged baseline. Relationship records are not judged.
    /// Ties keep candidate/baseline order; returned relevant records precede
    /// the retained baseline. An all-uncertain response preserves the baseline.
    pub fn apply(
        &self,
        relevance: &BTreeMap<String, RecallRelevance>,
    ) -> Result<(Vec<AttributedMemory>, Vec<EvidenceRecord>), RuntimeError> {
        let expected: BTreeSet<_> = self
            .episodic
            .offered
            .iter()
            .map(|record| record.id.as_str())
            .chain(
                self.evidence
                    .offered
                    .iter()
                    .map(|record| record.id.as_str()),
            )
            .collect();
        if relevance.len() != expected.len()
            || relevance.keys().any(|id| !expected.contains(id.as_str()))
        {
            return Err(ConversationError::InvalidDecision(
                "recall relevance keys must exactly match the offered candidate IDs".to_owned(),
            )
            .into());
        }
        let mut memories = self.relationships.clone();
        memories.extend(self.episodic.apply(relevance));
        Ok((memories, self.evidence.apply(relevance)))
    }
}

impl<T: Clone> RecallGroup<T> {
    fn build(
        baseline: Vec<T>,
        pool: Vec<T>,
        top_k: usize,
        id_of: impl Fn(&T) -> String,
        content_of: impl Fn(&T) -> Result<Value, RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        let mut seen = BTreeSet::new();
        let baseline: Vec<_> = baseline
            .into_iter()
            .map(|record| (id_of(&record), record))
            .filter(|(id, _)| seen.insert(id.clone()))
            .take(top_k)
            .collect();
        if top_k == 0 {
            return Ok(Self {
                baseline,
                offered: Vec::new(),
                top_k,
            });
        }
        let offer = |id: String, record: &T, baseline: bool| {
            let content = content_of(record)?;
            Ok::<_, RuntimeError>((content.to_string().len() <= MAX_CANDIDATE_BYTES).then(|| {
                OfferedRecord {
                    id,
                    content,
                    baseline,
                    record: record.clone(),
                }
            }))
        };
        let mut baseline_offers = Vec::new();
        for (id, record) in &baseline {
            if let Some(offered) = offer(id.clone(), record, true)? {
                baseline_offers.push(offered);
            }
        }
        let mut new_offers = Vec::new();
        for record in pool {
            let id = id_of(&record);
            if seen.insert(id.clone())
                && let Some(offered) = offer(id, &record, false)?
            {
                new_offers.push(offered);
                if new_offers.len() == CANDIDATES_PER_DOMAIN {
                    break;
                }
            }
        }
        let reserved = new_offers.len().min(NEW_CANDIDATE_SLOTS);
        let mut offered: Vec<_> = baseline_offers
            .into_iter()
            .take(CANDIDATES_PER_DOMAIN - reserved)
            .collect();
        let remaining = CANDIDATES_PER_DOMAIN - offered.len();
        offered.extend(new_offers.into_iter().take(remaining));
        Ok(Self {
            baseline,
            offered,
            top_k,
        })
    }

    /// Additional offers beyond [`CANDIDATES_PER_DOMAIN`], used by the
    /// declared path. Extras never displace baseline or pool candidates and
    /// dedup against both by candidate id; the same byte bound applies.
    /// Returns how many were actually offered.
    fn extend_offered(
        &mut self,
        records: Vec<(T, String)>,
        id_of: impl Fn(&T) -> String,
        content_of: impl Fn(&T, &str) -> Result<Value, RuntimeError>,
    ) -> Result<usize, RuntimeError> {
        let mut seen: BTreeSet<String> = self
            .baseline
            .iter()
            .map(|(id, _)| id.clone())
            .chain(self.offered.iter().map(|record| record.id.clone()))
            .collect();
        let mut added = 0;
        for (record, via) in records {
            let id = id_of(&record);
            if !seen.insert(id.clone()) {
                continue;
            }
            let content = content_of(&record, &via)?;
            if content.to_string().len() <= MAX_CANDIDATE_BYTES {
                self.offered.push(OfferedRecord {
                    id,
                    content,
                    baseline: false,
                    record,
                });
                added += 1;
            }
        }
        Ok(added)
    }

    fn apply(&self, relevance: &BTreeMap<String, RecallRelevance>) -> Vec<T> {
        let offered_ids: BTreeSet<_> = self
            .offered
            .iter()
            .map(|record| record.id.as_str())
            .collect();
        let mut selected: BTreeSet<_> = self
            .baseline
            .iter()
            .filter(|(id, _)| !offered_ids.contains(id.as_str()))
            .map(|(id, _)| id.as_str())
            .collect();
        for record in &self.offered {
            if selected.len() == self.top_k {
                break;
            }
            if matches!(relevance.get(&record.id), Some(RecallRelevance::Relevant)) {
                selected.insert(record.id.as_str());
            }
        }
        for (id, _) in &self.baseline {
            if selected.len() == self.top_k {
                break;
            }
            if matches!(relevance.get(id), Some(RecallRelevance::Uncertain)) {
                selected.insert(id.as_str());
            }
        }
        let mut records = Vec::new();
        for record in &self.offered {
            if matches!(relevance.get(&record.id), Some(RecallRelevance::Relevant))
                && selected.remove(record.id.as_str())
            {
                records.push(record.record.clone());
            }
        }
        for (id, record) in &self.baseline {
            if selected.remove(id.as_str()) {
                records.push(record.clone());
            }
        }
        records
    }
}

impl<T> OfferedRecord<T> {
    fn candidate(&self) -> RecallCandidate {
        RecallCandidate {
            id: self.id.clone(),
            content: self.content.clone(),
            baseline: self.baseline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamimusuhi_core::evidence::{
        EvidenceLookup, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
    };
    use kamimusuhi_core::ids::{CommitId, MemoryId, ProposalId};
    use kamimusuhi_core::memory::{LifecycleState, MemoryQuery, MemoryRepository, StateRecord};
    use kamimusuhi_core::mutation::{
        MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
    };
    use kamimusuhi_core::time::UtcTimestamp;
    use serde_json::Value;

    use crate::{ResourceImplementation, Runtime, RuntimeOptions};

    fn memory(id: u128, domain: MutationDomain, text: &str) -> AttributedMemory {
        AttributedMemory {
            record: StateRecord {
                state_record_id: MemoryId::from_u128(id),
                individual_id: IndividualId::from_u128(1),
                domain,
                subject_key: Some("alice".to_owned()),
                kind: "episode".to_owned(),
                payload: json!({"text": text}),
                lifecycle_state: LifecycleState::Active,
                created_commit_id: CommitId::from_u128(2),
                supersedes_state_record_id: None,
                superseded_by_state_record_id: None,
                evidence_refs: vec![EvidenceId::from_u128(id + 1000)],
                created_at: UtcTimestamp::from_unix_millis(id as i64),
            },
            independent_evidence_count: 1,
            root_evidence: vec![EvidenceId::from_u128(id + 1000)],
        }
    }

    fn episode(id: u128, text: &str) -> AttributedMemory {
        memory(id, MutationDomain::Episodic, text)
    }

    fn evidence(id: u128, text: &str) -> EvidenceRecord {
        EvidenceRecord {
            evidence_id: EvidenceId::from_u128(id),
            individual_id: IndividualId::from_u128(1),
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::UserUtterance,
            origin_class: OriginClass::Reported,
            payload: json!({"text": text}),
            source: EvidenceSource {
                source_id: Some("text-chat:alice".to_owned()),
                source_sequence: Some(id as u64),
                content_digest: Some(format!("original-{id}")),
            },
            retention_class: RetentionClass::Standard,
            created_at: UtcTimestamp::from_unix_millis(id as i64),
        }
    }

    fn pool(
        baseline_memories: Vec<AttributedMemory>,
        baseline_evidence: Vec<EvidenceRecord>,
        episodic: Vec<AttributedMemory>,
        evidence: Vec<EvidenceRecord>,
        params: &OperativeParams,
    ) -> RecallPool {
        pool_with(
            baseline_memories,
            baseline_evidence,
            episodic,
            evidence,
            params,
            UtcTimestamp::from_unix_millis(0),
            DeclaredSelection::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pool_with(
        baseline_memories: Vec<AttributedMemory>,
        baseline_evidence: Vec<EvidenceRecord>,
        episodic: Vec<AttributedMemory>,
        evidence: Vec<EvidenceRecord>,
        params: &OperativeParams,
        now: UtcTimestamp,
        declared: DeclaredSelection,
    ) -> RecallPool {
        RecallPool::from_records(
            baseline_memories,
            baseline_evidence,
            episodic,
            evidence,
            Vec::new(),
            false,
            &RecallScope {
                individual_id: IndividualId::from_u128(1),
                subject: "alice",
                source_id: "text-chat:alice",
                exclude: &BTreeSet::from([EvidenceId::from_u128(99)]),
                now,
            },
            params,
            declared,
        )
        .unwrap()
    }

    fn uncertain(pool: &RecallPool) -> BTreeMap<String, RecallRelevance> {
        pool.candidates()
            .into_iter()
            .map(|candidate| (candidate.id, RecallRelevance::Uncertain))
            .collect()
    }

    #[test]
    fn zero_lexical_overlap_can_be_selected_without_changing_provenance() {
        let text = "会社には毎朝ロードバイクで通っています。";
        assert_eq!(c0::lexical_score("いつもの通勤手段は？", text), 0.0);
        let episode = episode(10, text);
        let mut utterance = evidence(11, text);
        utterance.kind = EvidenceKind::AgentUtterance;
        let pool = pool(
            Vec::new(),
            Vec::new(),
            vec![episode.clone()],
            vec![utterance.clone()],
            &OperativeParams::default(),
        );
        let candidates = pool.candidates();
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|candidate| !candidate.baseline));
        assert_eq!(candidates[0].content["memory"], json!(episode));
        assert_eq!(candidates[1].content["evidence"], json!(utterance));
        assert_eq!(candidates[1].content["speaker"], "assistant");
        assert_eq!(candidates[1].content["is_durable_belief"], false);
        let relevance = candidates
            .into_iter()
            .map(|candidate| (candidate.id, RecallRelevance::Relevant))
            .collect();
        assert_eq!(
            pool.apply(&relevance).unwrap(),
            (vec![episode], vec![utterance])
        );
        assert_eq!(pool.baseline(), (Vec::new(), Vec::new()));
    }

    #[test]
    fn pools_exclude_other_subjects_individuals_noncurrent_and_nonutterance_records() {
        let valid = episode(10, "current episode");
        let mut other_subject = episode(11, "other subject");
        other_subject.record.subject_key = Some("bob".to_owned());
        let mut other_individual = episode(12, "other individual");
        other_individual.record.individual_id = IndividualId::from_u128(2);
        let mut invalidated = episode(13, "invalidated");
        invalidated.record.lifecycle_state = LifecycleState::Invalidated;
        let mut superseded = episode(14, "superseded");
        superseded.record.lifecycle_state = LifecycleState::Superseded;
        let relationship = memory(15, MutationDomain::Relationship, "relationship stays");
        let self_model = memory(16, MutationDomain::SelfModel, "self must not enter");
        let memory_inputs = vec![
            valid.clone(),
            other_subject,
            other_individual,
            invalidated,
            superseded,
            relationship.clone(),
            self_model,
        ];
        let valid_raw = evidence(20, "raw utterance");
        let mut other_source = evidence(21, "other source");
        other_source.source.source_id = Some("text-chat:bob".to_owned());
        let mut wrong_individual = evidence(22, "wrong owner");
        wrong_individual.individual_id = IndividualId::from_u128(2);
        let mut derived = evidence(23, "summary is not a raw utterance");
        derived.kind = EvidenceKind::Summary;
        let mut no_text = evidence(24, "not available");
        no_text.payload = json!({"text": 42});
        let raw_inputs = vec![
            valid_raw.clone(),
            other_source,
            wrong_individual,
            derived,
            no_text,
            evidence(99, "already in visible history"),
        ];
        let pool = pool(
            memory_inputs.clone(),
            raw_inputs.clone(),
            memory_inputs,
            raw_inputs,
            &OperativeParams::default(),
        );
        assert_eq!(pool.candidates().len(), 2);
        assert_eq!(
            pool.baseline(),
            (vec![relationship.clone(), valid], vec![valid_raw])
        );
        let relevance = pool
            .candidates()
            .into_iter()
            .map(|candidate| (candidate.id, RecallRelevance::Irrelevant))
            .collect();
        assert_eq!(
            pool.apply(&relevance).unwrap(),
            (vec![relationship], Vec::new())
        );
    }

    #[test]
    fn uncertain_keeps_only_the_baseline_and_rejects_unknown_or_missing_ids() {
        let old = episode(10, "baseline");
        let raw = evidence(11, "baseline utterance");
        let pool = pool(
            vec![old.clone()],
            vec![raw.clone()],
            vec![episode(12, "new")],
            vec![evidence(13, "new utterance")],
            &OperativeParams::default(),
        );
        let relevance = uncertain(&pool);
        assert_eq!(pool.apply(&relevance).unwrap(), (vec![old], vec![raw]));
        let mut missing = relevance.clone();
        missing.pop_first();
        assert!(pool.apply(&missing).is_err());
        let mut unknown = relevance.clone();
        unknown.insert("invented".to_owned(), RecallRelevance::Relevant);
        assert!(pool.apply(&unknown).is_err());
        missing.insert("invented".to_owned(), RecallRelevance::Relevant);
        assert!(
            pool.apply(&missing).is_err(),
            "equal counts must not hide unknown IDs"
        );
    }

    #[test]
    fn relevant_is_prioritized_with_separate_top_k_and_no_utterance_promotion() {
        let first = episode(10, "baseline retained when uncertain");
        let rejected = episode(11, "baseline rejected");
        let newcomer = episode(12, "relevant newcomer");
        let new_raw = evidence(22, "relevant new utterance");
        let second_raw = evidence(23, "another relevant utterance");
        let pool = pool(
            vec![first.clone(), rejected.clone()],
            vec![evidence(20, "old one"), evidence(21, "old two")],
            vec![newcomer.clone(), episode(13, "uncertain new memory")],
            vec![new_raw.clone(), second_raw.clone()],
            &OperativeParams::default(),
        );
        let mut relevance = uncertain(&pool);
        relevance.insert(
            format!("memory_{}", rejected.record.state_record_id),
            RecallRelevance::Irrelevant,
        );
        relevance.insert(
            format!("memory_{}", newcomer.record.state_record_id),
            RecallRelevance::Relevant,
        );
        relevance.insert(
            format!("evidence_{}", new_raw.evidence_id),
            RecallRelevance::Relevant,
        );
        relevance.insert(
            format!("evidence_{}", second_raw.evidence_id),
            RecallRelevance::Relevant,
        );
        assert_eq!(
            pool.apply(&relevance).unwrap(),
            (vec![newcomer, first], vec![new_raw, second_raw])
        );
    }

    #[test]
    fn candidate_budget_reserves_new_slots_and_protects_unjudged_baseline() {
        let mut params = OperativeParams::default();
        params.retrieval.episodic_top_k = 5;
        params.retrieval.evidence_top_k = 5;
        let memories: Vec<_> = (10..15).map(|id| episode(id, "baseline")).collect();
        let raw: Vec<_> = (20..25).map(|id| evidence(id, "baseline")).collect();
        let pool = pool(
            memories.clone(),
            raw.clone(),
            (30..36).map(|id| episode(id, "new")).collect(),
            (40..46).map(|id| evidence(id, "new")).collect(),
            &params,
        );
        let candidates = pool.candidates();
        assert_eq!(candidates.len(), 8);
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.baseline)
                .count(),
            4
        );
        assert_eq!(pool.apply(&uncertain(&pool)).unwrap(), pool.baseline());
        let relevance = candidates
            .into_iter()
            .map(|candidate| {
                let answer = if candidate.baseline {
                    RecallRelevance::Irrelevant
                } else {
                    RecallRelevance::Relevant
                };
                (candidate.id, answer)
            })
            .collect();
        let (selected_memories, selected_raw) = pool.apply(&relevance).unwrap();
        assert_eq!(selected_memories.len(), 5);
        assert_eq!(selected_raw.len(), 5);
        assert_eq!(&selected_memories[2..], &memories[2..]);
        assert_eq!(&selected_raw[2..], &raw[2..]);
    }

    #[test]
    fn oversize_baseline_is_never_truncated_sent_or_displaced() {
        let mut params = OperativeParams::default();
        params.retrieval.episodic_top_k = 1;
        params.retrieval.evidence_top_k = 1;
        let huge = "あ".repeat(MAX_CANDIDATE_BYTES);
        let old = episode(10, &huge);
        let raw = evidence(11, &huge);
        let pool = pool(
            vec![old.clone()],
            vec![raw.clone()],
            vec![episode(12, &huge), episode(13, "small\ncomplete text")],
            vec![
                evidence(14, &huge),
                evidence(15, "small\ncomplete utterance"),
            ],
            &params,
        );
        let candidates = pool.candidates();
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|candidate| !candidate.baseline));
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.content.to_string().len() <= MAX_CANDIDATE_BYTES)
        );
        assert_eq!(
            candidates[0].content["memory"]["record"]["payload"]["text"],
            "small\ncomplete text"
        );
        let relevance = candidates
            .into_iter()
            .map(|candidate| (candidate.id, RecallRelevance::Relevant))
            .collect();
        assert_eq!(pool.apply(&relevance).unwrap(), (vec![old], vec![raw]));
    }

    #[test]
    fn zero_top_k_disables_that_domain_and_duplicates_remain_unique() {
        let baseline_memory = episode(10, "same memory");
        let raw = evidence(11, "same evidence");
        let relationship = memory(12, MutationDomain::Relationship, "relationship");
        let recall_pool = pool(
            vec![
                baseline_memory.clone(),
                baseline_memory.clone(),
                relationship.clone(),
            ],
            vec![raw.clone(), raw.clone()],
            vec![baseline_memory.clone(), baseline_memory.clone()],
            vec![raw.clone(), raw.clone()],
            &OperativeParams::default(),
        );
        assert_eq!(recall_pool.candidates().len(), 2);
        assert_eq!(
            recall_pool.apply(&uncertain(&recall_pool)).unwrap(),
            (
                vec![relationship.clone(), baseline_memory.clone()],
                vec![raw.clone()]
            )
        );
        let mut params = OperativeParams::default();
        params.retrieval.episodic_top_k = 0;
        params.retrieval.evidence_top_k = 0;
        let disabled = pool(
            vec![baseline_memory.clone(), relationship.clone()],
            vec![raw.clone()],
            vec![baseline_memory],
            vec![raw],
            &params,
        );
        assert!(disabled.candidates().is_empty());
        assert_eq!(
            disabled.apply(&BTreeMap::new()).unwrap(),
            (vec![relationship], Vec::new())
        );
        assert!(
            disabled
                .apply(&BTreeMap::from([(
                    "invented".to_owned(),
                    RecallRelevance::Relevant,
                )]))
                .is_err()
        );
    }

    #[test]
    fn records_outside_the_declared_validity_window_are_skipped_and_counted() {
        let now = UtcTimestamp::from_unix_millis(1_000_000);
        let mut expired = episode(10, "no longer valid");
        expired.record.payload = json!({"text": "no longer valid", "valid_to": 500});
        let mut future = episode(11, "not yet valid");
        future.record.payload = json!({"text": "not yet valid", "valid_from": 2_000});
        let current = episode(12, "valid episode");
        let pool = pool_with(
            vec![expired.clone(), future.clone(), current.clone()],
            Vec::new(),
            vec![expired, future, current.clone()],
            Vec::new(),
            &OperativeParams::default(),
            now,
            DeclaredSelection::default(),
        );
        assert_eq!(pool.stats().expired_skipped, 2);
        assert_eq!(pool.baseline(), (vec![current], Vec::new()));
        // Only the valid record is offered, as the baseline candidate.
        assert_eq!(pool.candidates().len(), 1);
        assert_eq!(
            pool.apply(&uncertain(&pool)).unwrap(),
            (vec![episode(12, "valid episode")], Vec::new())
        );
    }

    #[test]
    fn declared_path_items_are_extra_candidates_with_via_labels() {
        let baseline = episode(10, "lexical baseline");
        let linked = episode(50, "reached through a state link");
        let tagged = episode(51, "reached through a shared tag");
        let declared = DeclaredSelection {
            link: vec![DeclaredHit {
                record: linked.clone(),
                via: "link_hop_1".to_owned(),
                in_degree: KNOT_MIN_IN_DEGREE,
            }],
            tag: vec![DeclaredHit {
                record: tagged.clone(),
                via: "tag".to_owned(),
                in_degree: 0,
            }],
        };
        let pool = pool_with(
            vec![baseline.clone()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &OperativeParams::default(),
            UtcTimestamp::from_unix_millis(0),
            declared,
        );
        assert_eq!(pool.stats().link_hits, 1);
        // The link hit is a knot (in-degree 2); the tag hit is not.
        assert_eq!(pool.stats().knot_hits, 1);
        assert_eq!(pool.stats().tag_hits, 1);
        let candidates = pool.candidates();
        // The regular baseline offer plus the two declared extras.
        assert_eq!(candidates.len(), 3);
        let by_id: BTreeMap<_, _> = candidates
            .iter()
            .map(|candidate| (candidate.id.as_str(), candidate))
            .collect();
        let link_id = format!("memory_{}", linked.record.state_record_id);
        let tag_id = format!("memory_{}", tagged.record.state_record_id);
        assert_eq!(by_id[link_id.as_str()].content["via"], "link_hop_1");
        assert_eq!(by_id[tag_id.as_str()].content["via"], "tag");
        assert!(!by_id[link_id.as_str()].baseline);
        // The judge gates them like any other candidate.
        let mut relevance = uncertain(&pool);
        relevance.insert(link_id, RecallRelevance::Relevant);
        assert_eq!(
            pool.apply(&relevance).unwrap(),
            (vec![linked, baseline], Vec::new())
        );
    }

    #[test]
    fn declared_path_items_dedup_against_existing_candidates() {
        let baseline = episode(10, "lexical baseline");
        let declared = DeclaredSelection {
            link: vec![
                DeclaredHit {
                    record: baseline.clone(),
                    via: "link_hop_1".to_owned(),
                    in_degree: 0,
                },
                DeclaredHit {
                    record: episode(50, "new declared record"),
                    via: "link_hop_2".to_owned(),
                    in_degree: 0,
                },
            ],
            tag: Vec::new(),
        };
        let pool = pool_with(
            vec![baseline.clone()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &OperativeParams::default(),
            UtcTimestamp::from_unix_millis(0),
            declared,
        );
        // The baseline record is not offered twice; only the new one is.
        assert_eq!(pool.stats().link_hits, 1);
        assert_eq!(pool.candidates().len(), 2);
    }

    fn pool_with_index(
        baseline_evidence: Vec<EvidenceRecord>,
        evidence_pool: Vec<EvidenceRecord>,
        index_hits: Vec<EvidenceRecord>,
        params: &OperativeParams,
    ) -> RecallPool {
        RecallPool::from_records(
            Vec::new(),
            baseline_evidence,
            Vec::new(),
            evidence_pool,
            index_hits,
            false,
            &RecallScope {
                individual_id: IndividualId::from_u128(1),
                subject: "alice",
                source_id: "text-chat:alice",
                exclude: &BTreeSet::from([EvidenceId::from_u128(99)]),
                now: UtcTimestamp::from_unix_millis(0),
            },
            params,
            DeclaredSelection::default(),
        )
        .unwrap()
    }

    #[test]
    fn index_hits_are_extra_judged_candidates_that_never_bypass_the_judge() {
        let params = OperativeParams::default();
        let baseline = evidence(1, "baseline utterance");
        let pooled = evidence(2, "utterance still in the recent pool");
        let old = evidence(3, "an utterance only the index still reaches");
        let mut foreign = evidence(4, "said in another source");
        foreign.source.source_id = Some("text-chat:bob".to_owned());
        let pool = pool_with_index(
            vec![baseline.clone()],
            vec![baseline.clone(), pooled.clone()],
            vec![
                // Already offered through the pool: not offered twice.
                pooled.clone(),
                // Another source, and an id already on screen: out of scope.
                foreign,
                evidence(99, "already presented this turn"),
                old.clone(),
            ],
            &params,
        );
        assert_eq!(pool.stats().index_hits, 1);
        assert!(!pool.stats().index_unavailable);
        let candidates = pool.candidates();
        let old_id = format!("evidence_{}", old.evidence_id);
        let offered = candidates
            .iter()
            .find(|candidate| candidate.id == old_id)
            .expect("the index hit must reach the judge");
        assert_eq!(offered.content["via"], "utterance_index");
        assert_eq!(offered.content["is_durable_belief"], false);
        assert!(!offered.baseline);
        // Pool candidates carry no via label, so the lanes stay tellable.
        let pooled_id = format!("evidence_{}", pooled.evidence_id);
        assert!(
            candidates
                .iter()
                .find(|candidate| candidate.id == pooled_id)
                .unwrap()
                .content
                .get("via")
                .is_none()
        );

        // An undecided judge keeps only the baseline: an index hit is never
        // injected on its own strength.
        let (_, kept) = pool.apply(&uncertain(&pool)).unwrap();
        assert_eq!(
            kept.iter().map(|r| r.evidence_id).collect::<Vec<_>>(),
            vec![baseline.evidence_id]
        );
        // Judged relevant, it is recalled with its provenance unchanged.
        let mut relevance = uncertain(&pool);
        relevance.insert(old_id, RecallRelevance::Relevant);
        let (_, kept) = pool.apply(&relevance).unwrap();
        let recalled = kept
            .iter()
            .find(|record| record.evidence_id == old.evidence_id)
            .expect("a relevant index hit is recalled");
        assert_eq!(recalled.source.content_digest, old.source.content_digest);
    }

    #[test]
    fn a_disabled_evidence_lane_offers_no_index_hits() {
        let mut params = OperativeParams::default();
        params.retrieval.evidence_top_k = 0;
        let pool = pool_with_index(
            Vec::new(),
            Vec::new(),
            vec![evidence(3, "reachable only through the index")],
            &params,
        );
        assert_eq!(pool.stats().index_hits, 0);
        assert!(pool.candidates().is_empty());
    }

    const DEDUP_SUBJECT: &str = "alice";
    const DEDUP_SOURCE: &str = "text-chat:alice";
    const DEDUP_QUERY: &str = "通勤";

    fn append_source_evidence(runtime: &Runtime, text: &str) -> EvidenceId {
        let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
        runtime
            .store()
            .append(NewEvidence {
                evidence_id,
                individual_id: runtime.individual_id(),
                session_id: None,
                turn_id: None,
                kind: EvidenceKind::UserUtterance,
                origin_class: OriginClass::Reported,
                payload: json!({"text": text}),
                source: EvidenceSource {
                    source_id: Some(DEDUP_SOURCE.to_owned()),
                    source_sequence: None,
                    content_digest: Some(format!("dedup-{evidence_id}")),
                },
                retention_class: RetentionClass::Standard,
            })
            .unwrap();
        evidence_id
    }

    #[test]
    fn operator_snapshot_scopes_and_resolves_before_ranking() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(112),
            ResourceImplementation::FakeA,
        )
        .unwrap();
        let load = |subject| {
            let snapshot =
                SqliteStore::open_read_snapshot(&dir.path().join("kamimusuhi.sqlite")).unwrap();
            operator_statements(&snapshot, runtime.individual_id(), subject).unwrap()
        };
        append_source_evidence(&runtime, "好きな色は青");
        let new = append_source_evidence(&runtime, "訂正、好きな色は緑");
        append_source_evidence(&runtime, "好きな色は何だっけ？");
        let (rows, _) = load(DEDUP_SUBJECT);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].evidence_id, new);
        assert_eq!(load("bob"), (vec![], None));
        let revoked = append_source_evidence(&runtime, "好きな色は撤回");
        let (rows, last) = load(DEDUP_SUBJECT);
        assert!(rows.is_empty());
        assert_eq!(last.unwrap().evidence_id, revoked);
    }

    #[test]
    fn fusion_selects_statements_before_top_k_and_preserves_scope() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(112),
            ResourceImplementation::FakeA,
        )
        .unwrap();
        let original = append_source_evidence(&runtime, "通勤は電車です。");
        let question = append_source_evidence(&runtime, "通勤は何だっけ？");
        append_source_evidence(&runtime, "/deep 通勤は何だっけ");
        let mut params = OperativeParams::default();
        params.retrieval.evidence_top_k = 1;
        let selected = |source, exclude: &BTreeSet<_>, statements_only: bool| {
            RecallPool::load_for_dialogue(
                runtime.store(),
                runtime.individual_id(),
                DEDUP_SUBJECT,
                source,
                "通勤は何だっけ？",
                &params,
                exclude,
                runtime.now(),
                statements_only.then_some(
                    &kamimusuhi_statements::selector::order as &crate::dialogue::StatementRanker,
                ),
            )
            .unwrap()
            .baseline()
            .1
        };
        let none = BTreeSet::new();
        assert_eq!(
            selected(DEDUP_SOURCE, &none, false)[0].evidence_id,
            question
        );
        assert_eq!(selected(DEDUP_SOURCE, &none, true)[0].evidence_id, original);
        assert!(selected("text-chat:bob", &none, true).is_empty());
        assert!(selected(DEDUP_SOURCE, &BTreeSet::from([original]), true).is_empty());
        let mut generated = evidence(7, "通勤は自転車です。");
        generated.kind = EvidenceKind::AgentUtterance;
        let mut rows = vec![generated];
        current_statements(&mut rows);
        assert!(rows.is_empty());
        let replacement = append_source_evidence(&runtime, "訂正、通勤は徒歩です。");
        assert_eq!(
            selected(DEDUP_SOURCE, &none, true)[0].evidence_id,
            replacement
        );
        append_source_evidence(&runtime, "その発言は撤回します。");
        assert!(selected(DEDUP_SOURCE, &none, true).is_empty());
        // With Fusion disabled the ordinary baseline still sees the question.
        assert_eq!(
            selected(DEDUP_SOURCE, &none, false)[0].evidence_id,
            question
        );
    }

    /// Activate one state record through the canonical path and return its id.
    fn activate_record(
        runtime: &Runtime,
        domain: MutationDomain,
        operation: MutationOperation,
        candidate: Value,
    ) -> MemoryId {
        let evidence = append_source_evidence(
            runtime,
            candidate["text"].as_str().unwrap_or("recall fixture"),
        );
        let writer = runtime.claim_writer().unwrap();
        let proposal_id = ProposalId::generate(runtime.ids().as_ref());
        let proposal = MutationProposal {
            proposal_id,
            individual_id: runtime.individual_id(),
            domain,
            operation,
            subject_key: Some(DEDUP_SUBJECT.to_owned()),
            candidate: candidate.clone(),
            expected_head: runtime.head().unwrap().expected(),
            evidence_refs: vec![evidence],
            supersedes: None,
            origin_class: OriginClass::Reported,
            derivation: None,
            requested_by: writer,
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: format!("recall-dedup-{proposal_id}"),
            created_at: runtime.now(),
        };
        assert!(
            runtime
                .kernel()
                .submit(&proposal)
                .unwrap()
                .receipt()
                .is_some(),
            "{operation:?} in {domain} must activate"
        );
        MemoryRepository::retrieve(
            runtime.store(),
            &MemoryQuery::current(runtime.individual_id())
                .in_domain(domain)
                .about(DEDUP_SUBJECT),
        )
        .unwrap()
        .into_iter()
        .find(|memory| memory.record.payload == candidate)
        .map(|memory| memory.record.state_record_id)
        .expect("the just-activated record must be retrievable")
    }

    fn candidate_view(pool: &RecallPool) -> Vec<(String, Value, bool)> {
        pool.candidates()
            .into_iter()
            .map(|candidate| (candidate.id, candidate.content, candidate.baseline))
            .collect()
    }

    /// The pre-dedup pipeline, written out explicitly over the public read
    /// paths plus per-record source checks. `RecallPool::load` must match it
    /// output-for-output while reading each pool and fact batch far less.
    #[allow(clippy::too_many_arguments)]
    fn reference_load(
        store: &SqliteStore,
        individual_id: IndividualId,
        params: &OperativeParams,
        exclude: &BTreeSet<EvidenceId>,
        now: UtcTimestamp,
    ) -> RecallPool {
        let baseline_memories =
            c0::retrieve_memories(store, individual_id, DEDUP_SUBJECT, DEDUP_QUERY, params)
                .unwrap();
        let baseline_evidence = c0::recall_evidence(
            store,
            individual_id,
            DEDUP_SOURCE,
            DEDUP_QUERY,
            params,
            exclude,
        )
        .unwrap();
        let episodic_pool: Vec<AttributedMemory> = if params.retrieval.episodic_top_k == 0 {
            Vec::new()
        } else {
            MemoryRepository::retrieve(
                store,
                &MemoryQuery::current(individual_id)
                    .in_domain(MutationDomain::Episodic)
                    .about(DEDUP_SUBJECT)
                    .limited(EPISODIC_POOL_LIMIT),
            )
            .unwrap()
            .into_iter()
            .filter(|memory| {
                crate::self_context::current_sources(
                    store,
                    individual_id,
                    &memory.record.evidence_refs,
                )
                .unwrap()
            })
            .collect()
        };
        let mut evidence_pool = if params.retrieval.evidence_top_k == 0 {
            Vec::new()
        } else {
            store
                .c0_evidence_pool(individual_id, params.retrieval.evidence_pool)
                .unwrap()
        };
        let facts = store
            .facts(
                &evidence_pool
                    .iter()
                    .map(|record| record.evidence_id)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        evidence_pool.retain(|record| {
            facts
                .get(record.evidence_id)
                .is_some_and(|f| !f.is_corrected && !f.root_evidence.is_empty())
        });
        let index_hits = c0::search_utterance_index(
            store,
            individual_id,
            DEDUP_SOURCE,
            DEDUP_QUERY,
            params,
            exclude,
            now,
        )
        .unwrap();
        let scope = RecallScope {
            individual_id,
            subject: DEDUP_SUBJECT,
            source_id: DEDUP_SOURCE,
            exclude,
            now,
        };
        let admissible: Vec<AttributedMemory> = episodic_pool
            .iter()
            .filter(|memory| scope.admits_memory(memory))
            .cloned()
            .collect();
        let declared = select_declared(
            store,
            store,
            &admissible,
            |record| {
                scope.admits_record(record)
                    && crate::self_context::current_sources(
                        store,
                        individual_id,
                        &record.evidence_refs,
                    )
                    .unwrap_or(false)
            },
            DEDUP_QUERY,
            &params.retrieval,
            now,
        );
        RecallPool::from_records(
            baseline_memories,
            baseline_evidence,
            episodic_pool,
            evidence_pool,
            index_hits,
            false,
            &scope,
            params,
            declared,
        )
        .unwrap()
    }

    #[test]
    fn load_matches_the_reference_pipeline_while_batching_store_reads() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(93),
            ResourceImplementation::FakeA,
        )
        .unwrap();

        // Twenty episodic records, each citing its own utterance: the old
        // path resolved every citation separately, twice (direct + roots).
        for index in 0..20 {
            activate_record(
                &runtime,
                MutationDomain::Episodic,
                MutationOperation::Capture,
                json!({
                    "text": if index % 2 == 0 {
                        format!("通勤の思い出 {index}")
                    } else {
                        format!("別の記録 {index}")
                    },
                    "marker": index,
                }),
            );
        }
        activate_record(
            &runtime,
            MutationDomain::Relationship,
            MutationOperation::Fact,
            json!({"preference": "通勤はロードバイク", "marker": "relationship"}),
        );
        // Uncited utterances still part of the evidence pool: their facts are
        // a second batch, not one read per record.
        for index in 0..3 {
            append_source_evidence(&runtime, &format!("通勤の証言 {index}"));
        }

        let params = OperativeParams::default();
        let exclude = BTreeSet::new();
        let now = runtime.now();
        let reference = reference_load(
            runtime.store(),
            runtime.individual_id(),
            &params,
            &exclude,
            now,
        );

        c0::reset_recall_test_counters();
        let actual = RecallPool::load(
            runtime.store(),
            runtime.individual_id(),
            DEDUP_SUBJECT,
            DEDUP_SOURCE,
            DEDUP_QUERY,
            &params,
            &exclude,
            now,
        )
        .unwrap();
        let counters = c0::recall_test_counters();

        assert_eq!(actual.baseline(), reference.baseline());
        assert_eq!(candidate_view(&actual), candidate_view(&reference));
        assert_eq!(actual.stats(), reference.stats());

        // Each pool is read once per turn, and all citation checks share a
        // handful of fact batches instead of two reads per record.
        assert_eq!(counters.episodic_pool_fetches, 1);
        assert_eq!(counters.evidence_pool_fetches, 1);
        assert!(
            counters.fact_batches <= 3,
            "expected a few batched fact reads, got {}",
            counters.fact_batches
        );
        assert!(
            counters.fact_batches < 20,
            "fact reads must not scale with the number of records"
        );
    }

    #[test]
    fn facts_are_memoized_per_id_including_absent_ones() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(77),
            ResourceImplementation::FakeA,
        )
        .unwrap();
        let present = append_source_evidence(&runtime, "memoise this citation");
        let absent = EvidenceId::from_u128(0xDEAD_BEEF);
        let mut facts = c0::FactCache::new();

        c0::reset_recall_test_counters();
        facts
            .current_sources_of(runtime.store(), runtime.individual_id(), &[present, absent])
            .unwrap();
        assert_eq!(
            c0::recall_test_counters().fact_batches,
            1,
            "present and absent ids resolve in one batched read"
        );

        // Re-reads, in any order and with overlap, never reach the store —
        // not even for the id that does not exist.
        for refs in [vec![present, absent], vec![absent], vec![present]] {
            facts
                .current_sources_of(runtime.store(), runtime.individual_id(), &refs)
                .unwrap();
        }
        assert_eq!(c0::recall_test_counters().fact_batches, 1);

        // A genuinely new id costs exactly one more batched read.
        facts
            .current_sources_of(
                runtime.store(),
                runtime.individual_id(),
                &[EvidenceId::from_u128(0xDEAD_F00D)],
            )
            .unwrap();
        assert_eq!(c0::recall_test_counters().fact_batches, 2);
    }

    #[test]
    fn warmed_currency_matches_per_record_lookup_in_two_batches() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(
            dir.path(),
            RuntimeOptions::deterministic(77),
            ResourceImplementation::FakeA,
        )
        .unwrap();
        for index in 0..8 {
            activate_record(
                &runtime,
                MutationDomain::Episodic,
                MutationOperation::Capture,
                json!({"text": format!("通勤の記録 {index}"), "marker": index}),
            );
        }
        let memories = MemoryRepository::retrieve(
            runtime.store(),
            &MemoryQuery::current(runtime.individual_id())
                .in_domain(MutationDomain::Episodic)
                .about(DEDUP_SUBJECT),
        )
        .unwrap();
        assert!(
            memories.len() >= 8,
            "the fixture must hold a pool worth batching: {}",
            memories.len()
        );

        let source_refs: Vec<Vec<EvidenceId>> = memories
            .iter()
            .map(|memory| memory.record.evidence_refs.clone())
            .collect();
        let mut facts = c0::FactCache::new();
        c0::reset_recall_test_counters();
        facts
            .warm_sources(runtime.store(), runtime.individual_id(), &source_refs)
            .unwrap();
        for memory in &memories {
            assert_eq!(
                facts.current_sources(runtime.individual_id(), &memory.record.evidence_refs),
                crate::self_context::current_sources(
                    runtime.store(),
                    runtime.individual_id(),
                    &memory.record.evidence_refs,
                )
                .unwrap(),
                "record {} keeps its verdict",
                memory.record.state_record_id,
            );
        }

        let batches = c0::recall_test_counters().fact_batches;
        assert!(
            batches <= 2,
            "one lane warms in at most two batched reads, not the {} the per-record path spends: {batches}",
            memories.len() * 2
        );
        assert!(batches < memories.len(), "{batches} vs {}", memories.len());
    }
}

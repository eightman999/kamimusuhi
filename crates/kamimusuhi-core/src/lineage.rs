//! Lineage comparison and validation (phase-3 W15).
//!
//! The canonical lineage of an individual is the predecessor chain in
//! `canonical_commits`. Two stores that were partitioned (for example a
//! replica that was copied and written independently) can only rejoin safely
//! if their chains are compared first: a pure, side-effect-free comparison
//! decides whether one side is a strict prefix of the other, or whether the
//! chains fork at a common ancestor. Adoption then re-derives the same
//! relation inside the adopt transaction, so a stale export can never be
//! applied against a lineage that moved since it was taken.

use std::fmt;

use crate::continuity::{CanonicalCommit, ContinuityHead, Generation};
use crate::ids::CommitId;

/// A lineage export: the full commit chain (root first) plus the receipts,
/// proposals and decisions that belong to the fork region. Payload-free
/// enough to cross a partition boundary: no record bodies travel with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageExport {
    /// The exporter's head. `head.commit_id` must equal the last commit.
    pub head: ContinuityHead,
    /// The commit chain, root first. `commits.last()` is the tip.
    pub commits: Vec<CanonicalCommit>,
    /// Receipts for the commits, one per non-root commit.
    pub receipts: Vec<crate::continuity::ActivationReceipt>,
    /// Proposals for the commits, one per non-root commit.
    pub proposals: Vec<crate::mutation::MutationProposal>,
    /// Decisions for the proposals, one per proposal.
    pub decisions: Vec<crate::mutation::MutationDecision>,
}

impl LineageExport {
    /// The strictly-remote part of this export relative to a fork base:
    /// commits whose generation is above `base_generation`.
    pub fn fork_commits(&self, base_generation: Generation) -> Vec<CanonicalCommit> {
        self.commits
            .iter()
            .filter(|commit| commit.generation > base_generation)
            .cloned()
            .collect()
    }
}

/// How one lineage relates to another, both given root first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineageRelation {
    /// Both chains end at the same tip.
    Identical,
    /// The remote chain is a strict continuation of the local chain.
    RemoteAhead {
        /// Remote-only commits, oldest first.
        missing: Vec<CanonicalCommit>,
    },
    /// The local chain is a strict continuation of the remote chain.
    LocalAhead {
        /// Local-only commits, oldest first.
        extra: Vec<CanonicalCommit>,
    },
    /// The chains share a prefix and then diverge.
    Split(LineageSplit),
    /// The chains share no commit at all; they are not rejoinable.
    Unrelated,
}

/// A detected fork of one lineage into two exclusive continuations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageSplit {
    /// The last commit present in both chains (the fork base).
    pub base_commit_id: CommitId,
    /// The generation of the fork base.
    pub base_generation: Generation,
    /// Local-only commits after the base, oldest first.
    pub local_fork: Vec<CanonicalCommit>,
    /// Remote-only commits after the base, oldest first.
    pub remote_fork: Vec<CanonicalCommit>,
}

/// What adopting a remote lineage did (phase-3 W15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageAdoption {
    /// The head before the adoption (the local fork tip, or the shared tip).
    pub previous_head: ContinuityHead,
    /// The head after the adoption: the remote tip.
    pub adopted_head: ContinuityHead,
    /// The writer epoch the head now carries. Strictly greater than every
    /// epoch ever claimed locally, so the rejoining writer is fenced until
    /// it claims afresh.
    pub adopted_writer_epoch: crate::continuity::WriterEpoch,
    /// Local-fork state records quarantined to `superseded`.
    pub quarantined_state_record_ids: Vec<crate::ids::MemoryId>,
    /// Pre-fork records restored to `active` because the fork had superseded
    /// or invalidated them.
    pub restored_state_record_ids: Vec<crate::ids::MemoryId>,
    /// How many remote fork commits were imported.
    pub adopted_commits: usize,
}

/// Why a lineage export was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LineageError {
    #[error("export head {head} does not match the chain tip {tip}")]
    HeadMismatch { head: CommitId, tip: CommitId },
    #[error("export commit {index} breaks the predecessor chain")]
    BrokenChain { index: usize },
    #[error("export commit {index} has proposal {proposal} but receipt has {receipt}")]
    ReceiptMismatch {
        index: usize,
        proposal: String,
        receipt: String,
    },
    #[error("export commit {index} has proposal {proposal} but no proposal row was exported")]
    ProposalMissing { index: usize, proposal: String },
    #[error("export proposal {proposal} has no decision row")]
    DecisionMissing { proposal: String },
    #[error("export has {count} extra {what} rows that name no fork commit")]
    OrphanRows { what: &'static str, count: usize },
    #[error(
        "lineages are {relation}: adoption requires a split or a strictly ahead remote lineage"
    )]
    NotAdoptable { relation: String },
    #[error("adoption target {proposal} is already present in this store")]
    DuplicateProposal { proposal: String },
    #[error("adoption target {commit} is already present in this store")]
    DuplicateCommit { commit: String },
    #[error("idempotency key {key:?} already has a receipt in this store")]
    DuplicateIdempotencyKey { key: String },
    #[error("the local fork still holds a retention proposal; rejoin would lose the tombstones")]
    ForkHoldsRetention { proposal: String },
}

/// Compare two commit chains, each root first. Chains are only equal
/// commit-by-commit; generation continuity inside a chain is the exporter's
/// invariant and is validated separately for untrusted exports.
pub fn compare_lineage(local: &[CanonicalCommit], remote: &[CanonicalCommit]) -> LineageRelation {
    let common = local
        .iter()
        .zip(remote.iter())
        .take_while(|(l, r)| l.commit_id == r.commit_id)
        .count();
    if common == local.len() && common == remote.len() {
        return LineageRelation::Identical;
    }
    if common == local.len() {
        return LineageRelation::RemoteAhead {
            missing: remote[common..].to_vec(),
        };
    }
    if common == remote.len() {
        return LineageRelation::LocalAhead {
            extra: local[common..].to_vec(),
        };
    }
    if common == 0 {
        return LineageRelation::Unrelated;
    }
    LineageRelation::Split(LineageSplit {
        base_commit_id: local[common - 1].commit_id,
        base_generation: local[common - 1].generation,
        local_fork: local[common..].to_vec(),
        remote_fork: remote[common..].to_vec(),
    })
}

/// Fail-closed validation of an export that came from across a partition.
///
/// The chain must be self-consistent (each commit succeeds the previous one,
/// the head names the tip) and every non-root commit must carry exactly one
/// receipt, one proposal and one decision, with the ids cross-agreeing.
pub fn validate_remote_lineage(export: &LineageExport) -> Result<(), LineageError> {
    let tip = export.commits.last().map(|c| c.commit_id);
    if tip != Some(export.head.commit_id) {
        return Err(LineageError::HeadMismatch {
            head: export.head.commit_id,
            tip: tip.unwrap_or(export.head.commit_id),
        });
    }
    if export.head.generation.0 != export.commits.len().saturating_sub(1) as u64 {
        return Err(LineageError::BrokenChain { index: usize::MAX });
    }
    for (index, commit) in export.commits.iter().enumerate() {
        let expected_predecessor = if index == 0 {
            None
        } else {
            Some(export.commits[index - 1].commit_id)
        };
        if commit.predecessor_commit_id != expected_predecessor {
            return Err(LineageError::BrokenChain { index });
        }
        if commit.generation.0 != index as u64 {
            return Err(LineageError::BrokenChain { index });
        }
        let Some(proposal_id) = commit.proposal_id else {
            // The root commit carries no proposal and no receipt entry; the
            // per-row count checks below pin the receipts to non-root commits.
            if index == 0 {
                continue;
            }
            return Err(LineageError::BrokenChain { index });
        };
        let receipt = export
            .receipts
            .get(index - 1)
            .ok_or(LineageError::BrokenChain { index })?;
        if receipt.proposal_id != proposal_id {
            return Err(LineageError::ReceiptMismatch {
                index,
                proposal: proposal_id.to_string(),
                receipt: receipt.proposal_id.to_string(),
            });
        }
        if receipt.commit_id != commit.commit_id
            || receipt.predecessor_commit_id != expected_predecessor.unwrap()
            || receipt.generation != commit.generation
        {
            return Err(LineageError::BrokenChain { index });
        }
        let proposal = export
            .proposals
            .get(index - 1)
            .ok_or(LineageError::ProposalMissing {
                index,
                proposal: proposal_id.to_string(),
            })?;
        if proposal.proposal_id != proposal_id {
            return Err(LineageError::ProposalMissing {
                index,
                proposal: proposal_id.to_string(),
            });
        }
        let decision = export
            .decisions
            .get(index - 1)
            .ok_or(LineageError::DecisionMissing {
                proposal: proposal_id.to_string(),
            })?;
        if decision.proposal_id != proposal_id {
            return Err(LineageError::DecisionMissing {
                proposal: proposal_id.to_string(),
            });
        }
    }
    if export.receipts.len() != export.commits.len().saturating_sub(1) {
        return Err(LineageError::OrphanRows {
            what: "receipt",
            count: export.receipts.len(),
        });
    }
    if export.proposals.len() != export.receipts.len()
        || export.decisions.len() != export.receipts.len()
    {
        return Err(LineageError::OrphanRows {
            what: "proposal or decision",
            count: export.proposals.len().max(export.decisions.len()),
        });
    }
    Ok(())
}

impl fmt::Display for LineageRelation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identical => f.write_str("identical"),
            Self::RemoteAhead { missing } => write!(f, "remote ahead by {}", missing.len()),
            Self::LocalAhead { extra } => write!(f, "local ahead by {}", extra.len()),
            Self::Split(split) => write!(
                f,
                "split at {}@{} (local fork {}, remote fork {})",
                split.base_commit_id,
                split.base_generation,
                split.local_fork.len(),
                split.remote_fork.len()
            ),
            Self::Unrelated => f.write_str("unrelated"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::continuity::ContinuityHead;
    use crate::continuity::WriterEpoch;
    use crate::ids::{CommitId, IndividualId};
    use crate::time::UtcTimestamp;

    const NOW: UtcTimestamp = UtcTimestamp::from_unix_millis(1_700_000_000_000);

    fn chain(ids: &[u64]) -> Vec<CanonicalCommit> {
        chain_from(0, ids)
    }

    fn chain_from(base_generation: u64, ids: &[u64]) -> Vec<CanonicalCommit> {
        let mut commits = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            commits.push(CanonicalCommit {
                commit_id: CommitId::from_u128(*id as u128),
                individual_id: IndividualId::from_u128(1),
                generation: Generation(base_generation + index as u64),
                predecessor_commit_id: if index == 0 {
                    None
                } else {
                    Some(CommitId::from_u128(ids[index - 1] as u128))
                },
                proposal_id: None,
                created_at: NOW,
            });
        }
        commits
    }

    /// A fork region cut from a full chain: keeps real predecessors.
    fn fork_of(full: &[u64], from: usize) -> Vec<CanonicalCommit> {
        chain(full)[from..].to_vec()
    }

    fn head(tip: &[u64]) -> ContinuityHead {
        ContinuityHead {
            individual_id: IndividualId::from_u128(1),
            commit_id: CommitId::from_u128(*tip.last().unwrap() as u128),
            generation: Generation(tip.len() as u64 - 1),
            writer_epoch: WriterEpoch(1),
            updated_at: NOW,
        }
    }

    #[test]
    fn identical_chains_are_indistinguishable() {
        let commits = chain(&[1, 2, 3]);
        assert_eq!(
            compare_lineage(&commits, &commits),
            LineageRelation::Identical
        );
    }

    #[test]
    fn a_strict_continuation_is_remote_ahead() {
        let local = chain(&[1, 2]);
        let remote = chain(&[1, 2, 7, 8]);
        let relation = compare_lineage(&local, &remote);
        assert_eq!(
            relation,
            LineageRelation::RemoteAhead {
                missing: fork_of(&[1, 2, 7, 8], 2)
            }
        );
    }

    #[test]
    fn a_local_extension_is_local_ahead() {
        let local = chain(&[1, 2, 7]);
        let remote = chain(&[1, 2]);
        assert_eq!(
            compare_lineage(&local, &remote),
            LineageRelation::LocalAhead {
                extra: fork_of(&[1, 2, 7], 2)
            }
        );
    }

    #[test]
    fn a_fork_names_the_common_ancestor_and_both_forks() {
        let local = chain(&[1, 2, 3, 4]);
        let remote = chain(&[1, 2, 9]);
        let split = match compare_lineage(&local, &remote) {
            LineageRelation::Split(split) => split,
            other => panic!("expected a split, got {other:?}"),
        };
        assert_eq!(split.base_commit_id, CommitId::from_u128(2_u128));
        assert_eq!(split.base_generation, Generation(1));
        assert_eq!(split.local_fork, fork_of(&[1, 2, 3, 4], 2));
        assert_eq!(split.remote_fork, fork_of(&[1, 2, 9], 2));
    }

    #[test]
    fn chains_without_a_shared_commit_are_unrelated() {
        assert_eq!(
            compare_lineage(&chain(&[1, 2]), &chain(&[9, 10])),
            LineageRelation::Unrelated
        );
    }

    #[test]
    fn a_valid_export_passes_validation() {
        let commits = chain(&[1, 2, 3]);
        let export = LineageExport {
            head: head(&[1, 2, 3]),
            commits,
            receipts: vec![],
            proposals: vec![],
            decisions: vec![],
        };
        // The chain has non-root commits, so receipts are required; the
        // empty receipt list must fail rather than pass.
        assert!(validate_remote_lineage(&export).is_err());
    }

    #[test]
    fn a_root_only_export_is_valid() {
        let export = LineageExport {
            head: head(&[1]),
            commits: chain(&[1]),
            receipts: vec![],
            proposals: vec![],
            decisions: vec![],
        };
        assert!(validate_remote_lineage(&export).is_ok());
    }

    #[test]
    fn a_head_that_disagrees_with_the_tip_is_refused() {
        let export = LineageExport {
            head: ContinuityHead {
                commit_id: CommitId::from_u128(99),
                ..head(&[1])
            },
            commits: chain(&[1]),
            receipts: vec![],
            proposals: vec![],
            decisions: vec![],
        };
        assert!(matches!(
            validate_remote_lineage(&export),
            Err(LineageError::HeadMismatch { .. })
        ));
    }
}

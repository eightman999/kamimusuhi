-- Schema v8: retention enforcement ledger and tombstone marker.
--
-- Retention does not hard-delete evidence rows. A due record keeps its ID,
-- lineage edges and minimal metadata (kind, origin, source) so the audit trail
-- still explains what was removed, but its content is replaced by a minimal
-- tombstone and `deleted_at` marks it dead. `evidence_deletions` is the durable
-- "what/why/under which receipt" ledger; the full closure report also lands in
-- one `retention.enforced` audit event, written in the same transaction as the
-- canonical commit that authorised it.
--
-- `utterance_index*` and `state_records` are derived views. Deletion purges or
-- invalidates them; they are never the source of truth and can be rebuilt from
-- the surviving canonical evidence.
--
-- Never edit this file after it has shipped; add a new migration instead.

ALTER TABLE evidence_records ADD COLUMN deleted_at INTEGER;

CREATE INDEX evidence_retention_live
    ON evidence_records(individual_id, retention_class, created_at, evidence_id)
    WHERE deleted_at IS NULL;

CREATE TABLE evidence_deletions (
    deletion_seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    evidence_id         TEXT NOT NULL UNIQUE REFERENCES evidence_records(evidence_id),
    individual_id       TEXT NOT NULL REFERENCES individuals(individual_id),
    -- The class the record actually had, not the decision's class.
    retention_class     TEXT NOT NULL,
    reason              TEXT NOT NULL,
    -- 1 = due by its own age; 0 = pulled in as derived/duplicate material.
    is_target           INTEGER NOT NULL CHECK (is_target IN (0, 1)),
    -- Due target(s) this record descends from. Empty for a target itself.
    origin_targets_json TEXT NOT NULL,
    proposal_id         TEXT NOT NULL REFERENCES mutation_proposals(proposal_id),
    -- The commit and receipt are inserted later in the same transaction.
    commit_id           TEXT NOT NULL
                        REFERENCES canonical_commits(commit_id) DEFERRABLE INITIALLY DEFERRED,
    receipt_id          TEXT NOT NULL
                        REFERENCES activation_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    deleted_at          INTEGER NOT NULL
) STRICT;

CREATE INDEX evidence_deletions_by_individual
    ON evidence_deletions(individual_id, deleted_at, evidence_id);

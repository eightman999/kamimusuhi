-- Schema v11: multi-writer handoff and lineage rejoin (phase-3 W15).
--
-- `writer_epochs` gains `released_at`: a graceful writer records the moment
-- it stopped writing. A released epoch is fenced from `activate` even though
-- the numeric epoch has not moved, so a handover can never double-write.
-- The column is nullable and no existing row changes: older databases keep
-- behaving exactly as before (NULL means "not released").
--
-- `mutation_proposals` gains `derivation_json`: the derivation provenance of
-- a belief proposal, previously recoverable only from the derivation graph.
-- Storing it on the proposal row lets a lineage export round-trip a proposal
-- (and its payload fingerprint, which covers the derivation in citation
-- order) without guessing the citation order back from graph edges. Rows
-- written before v11 keep NULL; the export falls back to the graph edges for
-- those, best-effort and order-normalised.

ALTER TABLE writer_epochs ADD COLUMN released_at INTEGER;
ALTER TABLE mutation_proposals ADD COLUMN derivation_json TEXT;

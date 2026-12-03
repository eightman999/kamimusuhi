-- Schema v8: the belief layer (phase-3 W12).
--
-- state_derivations is the durable Claim -> Belief dependency graph: one row
-- per directed edge from a derived state record to an upstream state record
-- it depends on. A row's absence means the derived record is a claim
-- (evidence-derived); a belief always has at least one upstream.
--
-- Edges point from the newer derived record to the older upstream record, and
-- a record can never be its own upstream, so the persisted graph is acyclic by
-- construction: activation only ever appends a fresh node whose upstreams are
-- already-current records.
--
-- Never edit this file after it has shipped; add a new migration instead.

CREATE TABLE state_derivations (
    derived_state_record_id  TEXT NOT NULL REFERENCES state_records(state_record_id),
    upstream_state_record_id TEXT NOT NULL REFERENCES state_records(state_record_id),
    rule                     TEXT NOT NULL
                             CHECK (rule IN ('abstraction', 'inference', 'consolidation', 'reinterpretation')),
    created_at               INTEGER NOT NULL,
    PRIMARY KEY (derived_state_record_id, upstream_state_record_id),
    CHECK (derived_state_record_id <> upstream_state_record_id)
) STRICT;

CREATE INDEX state_derivations_by_upstream
    ON state_derivations(upstream_state_record_id);
CREATE INDEX state_derivations_by_derived
    ON state_derivations(derived_state_record_id);

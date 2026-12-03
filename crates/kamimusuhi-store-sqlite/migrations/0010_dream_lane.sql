-- Schema v10: the dream lane (phase-3 W14).
--
-- W14 adds the `recombination` derivation rule: a dream recombines episodic
-- records into a hypothesis none of them states alone. SQLite CHECK
-- constraints cannot be altered in place, so the graph table is rebuilt and
-- the existing edges are copied row for row; the graph's shape, keys and
-- referential guarantees are unchanged.

CREATE TABLE state_derivations_v10 (
    derived_state_record_id  TEXT NOT NULL REFERENCES state_records(state_record_id),
    upstream_state_record_id TEXT NOT NULL REFERENCES state_records(state_record_id),
    rule                     TEXT NOT NULL
                             CHECK (rule IN ('abstraction', 'inference', 'consolidation', 'reinterpretation', 'recombination')),
    created_at               INTEGER NOT NULL,
    PRIMARY KEY (derived_state_record_id, upstream_state_record_id),
    CHECK (derived_state_record_id <> upstream_state_record_id)
) STRICT;

INSERT INTO state_derivations_v10
    SELECT derived_state_record_id, upstream_state_record_id, rule, created_at
    FROM state_derivations;

DROP TABLE state_derivations;
ALTER TABLE state_derivations_v10 RENAME TO state_derivations;

CREATE INDEX state_derivations_by_upstream
    ON state_derivations(upstream_state_record_id);
CREATE INDEX state_derivations_by_derived
    ON state_derivations(derived_state_record_id);

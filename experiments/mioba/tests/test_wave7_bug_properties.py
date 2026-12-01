"""Property-based regression tests for historical MIOBA bugs (Top-10 #10).

Covers:
- 6b9df15: develop(g) never mutates g (hash + canonical JSON invariant) and
  ADD_ORGAN_AT_BIRTH never reuses disabled organ IDs.
- d464a71: scientific_config_hash is invariant under arbitrary runtime-only
  config changes and deterministic across key orderings.
- 1371ce0: structure classification stays consistent with develop() wiring.
"""
from __future__ import annotations

import random

from experiments.mioba.development.phenotype import develop
from experiments.mioba.genome.hashing import (
    canonical_json,
    config_hash,
    genome_hash,
    split_config,
)
from experiments.mioba.genome.schema import ArtificialOrgan, fba0_genome


def test_prop_develop_never_mutates_genome_across_random_rules():
    """Commit 6b9df15: birth-stage GROW/SCALE/ADD rules must not mutate g."""
    rng = random.Random(20261201)
    for trial in range(40):
        g = fba0_genome(seed=trial + 1)
        g.artificial_organs.append(
            ArtificialOrgan(
                organ_id="dev_0",
                kind="reservoir",
                size=rng.randint(8, 32),
                enabled=rng.choice([True, False]),
            )
        )
        n_rules = rng.randint(1, 4)
        for _ in range(n_rules):
            op = rng.choice(
                ["ADD_ORGAN_AT_BIRTH", "GROW_ORGAN_AT_BIRTH", "SCALE_ORGAN_AT_BIRTH"]
            )
            if op == "ADD_ORGAN_AT_BIRTH":
                g.development_rules.append({"op": op, "size": rng.randint(4, 32)})
            elif op == "GROW_ORGAN_AT_BIRTH":
                g.development_rules.append(
                    {"op": op, "organ_id": "dev_0", "delta": rng.randint(1, 16)}
                )
            else:
                g.development_rules.append(
                    {
                        "op": op,
                        "organ_id": "dev_0",
                        "factor": round(rng.uniform(0.5, 2.0), 2),
                    }
                )
        g = g.finalize()

        before_hash = genome_hash(g)
        before_json = canonical_json(g)

        phen1 = develop(g, base_neurons=500)
        phen2 = develop(g, base_neurons=500)

        assert genome_hash(g) == before_hash
        assert canonical_json(g) == before_json
        assert phen1["artificial_organs"] == phen2["artificial_organs"]
        assert phen1["development"] == phen2["development"]

        # ADD_ORGAN_AT_BIRTH must never collide with an existing (even disabled) ID.
        ids = [o["organ_id"] for o in phen1["artificial_organs"]]
        assert len(ids) == len(set(ids)), f"duplicate organ IDs after develop: {ids}"


def test_prop_scientific_config_hash_ignores_runtime_only_fields():
    """Commit d464a71: changing runtime-only fields must never alter scientific hash."""
    rng = random.Random(99)
    base = {
        "population": {"size": 24, "elite": 4},
        "evolution": {"generations": 10},
        "fba": {"dt_ms": 0.5, "data_dir": "/tmp/a"},
        "functional_departure": {"severities": [0.1, 0.5], "execution_batch": 2},
        "gui": {"port": 8080},
        "worker": {"heartbeat_secs": 10, "execution_batch": 1},
    }
    base_sci, _ = split_config(base)
    base_sci_hash = config_hash(base_sci)

    for i in range(40):
        mutated = {
            "worker": {
                "heartbeat_secs": rng.randint(1, 120),
                "execution_batch": rng.randint(1, 16),
                "label": f"run-{i}",
            },
            "gui": {"port": rng.randint(1024, 65000), "theme": "dark"},
            "fba": {"dt_ms": 0.5, "data_dir": f"/var/tmp/dir_{i}"},
            "functional_departure": {
                "severities": [0.1, 0.5],
                "execution_batch": rng.randint(1, 32),
            },
            "evolution": {"generations": 10},
            "population": {"elite": 4, "size": 24},
        }
        sci, _ = split_config(mutated)
        assert config_hash(sci) == base_sci_hash

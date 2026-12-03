# Phase 3 implementation plan

Phase 2 (W6) delivered the cognitive resource router and secure transport.
Since then the runtime has accumulated W7–W9: organ wiring, formal invariants,
Library RAG, the task plane (agent_exec), the routing gate, and resident
self-improvement. This document plans the next waves. Later waves are named
for orientation; each wave is authorized individually when work starts.

Operator decisions recorded 2026-12-03:

- **Self-domain mutation is autonomous**, not approval-gated. It is bounded by
  rate limits and by the mutation policy, and every application is audited.
- The coding / sub-agent / model-routing harness is a first-class axis: the
  task plane is treated as the individual's hands, not as plumbing.
- Implementation may be delegated to the task plane itself (OpenCode Go /
  DeepSeek) under the normal self-improvement boundaries: model reports never
  count as validation.

Status of the three axes at plan time:

- **Known gaps** — `RetentionClass` is stored and acted on by nothing; no
  belief layer (state records depend only through evidence lineage); single
  writer with writer-epoch fencing only.
- **Sleep / self-update** — `c0` replay and idle cognition are experimental;
  no sleep scheduler, no dream pipeline; `MutationDomain::SelfModel` is always
  rejected (`SELF_DOMAIN_CONTAMINATION`).
- **Harness** — `route_gate` (8 lanes, billing classes, health tracking) and
  `agent_exec` (OpenCode / Devin / CommandCode / ACP executors) work; task
  results stop at external evidence and routing never learns.

```text
W10 retention ──► W11 harness ──┐
W12 belief layer ───────────────┼──► W13 sleep/replay ──► W14 dream/self-mutation
                                │
                                └──► W15 multi-writer（独立・後回し可）
```

W10 and W11 are independent and may start in parallel. W13 requires W12.
W15 is independent but deferred because fleet operation was not selected as an
axis.

---

## W10 — Retention and deletion enforcement

### Why

`RetentionClass` is declared, stored, and acted on by nothing. The deletion
closure of audit A04 does not exist. Consolidation (W13) needs retention
semantics first: replay cannot decide what to drop without them.

### Scope

- Deletion policy per `RetentionClass`: compute the closure of a retention
  decision across referencing evidence, derived views, and lineage receipts.
- Deletions enter as typed proposals through the Mutation Policy; no direct
  store deletes outside the commit path.
- Audit trail: what was deleted, why, under which lineage receipt.
- Deleted canonical material must leave derived views rebuildable from the
  remaining canonical evidence.

### Acceptance

- Deterministic retention-enforcement tests (each class, boundary dates).
- Post-deletion rebuild test for derived views.
- `cargo test --workspace` green.

---

## W11 — Coding / sub-agent / routing harness

### Why

The task plane works but its outputs dead-end: an agent's diff or report is
external evidence that nothing systematically ingests, routing decisions have
no recorded performance feedback, and model selection for coding lanes is not
benchmarked.

### Scope

- **Task-result evidence ingestion**: a structured path from harness output
  (diff, report, log) into the workspace/Library as attributed
  `EXTERNAL_RESOURCE_RESULT`. The "model reports never count as validation"
  boundary is preserved: ingestion is evidence, never belief.
- **Routing performance feedback**: extend `provider_bench` health tracking
  with per-lane success and quality scores, recorded into the route trace as
  decision grounds. Selection stays deterministic; this is evidence for the
  operator and future learned routing, not learned routing.
- **Sub-agent budgets**: depth and cost caps for tasks that spawn sub-tasks,
  with audit traces.
- **Coding lane benchmark suite**: a fixed task battery plus seeded harnesses
  for `CodeAgent` / `ResearchAgent` lanes, so executor and model choice can be
  justified by a reproducible run (see `task-battery.example.json`).

### Acceptance

- Route-trace completeness tests (every decision carries its grounds).
- Provenance tests for ingested task results.
- Benchmark suite runs reproducibly end-to-end.

---

## W12 — Belief layer

### Why

The largest structural gap from phase 1: there is no state→state dependency
graph, so a belief derived from other beliefs cannot be expressed. Without
it, consolidation and self-domain mutation have no legitimate output target.

### Scope

- Typed Claim (evidence-derived) → Belief (state-derived) graph with
  derivation provenance.
- Propagation on upstream change or deletion: invalidation or re-derivation
  requests, never silent divergence.
- Beliefs are canonical state but typed apart from evidence.

### Acceptance

- Graph integrity tests (cycle rejection, orphan detection).
- Deletion-propagation tests (interacts with W10 closure).
- Kani proofs for the core invariants, matching the existing proof regime.

---

## W13 — Sleep scheduler and C0 replay promotion

### Why

Idle-time consolidation is experimental. The architecture (8.1–8.2) calls for
a scheduler that decides when offline processes run.

### Scope

- Deterministic sleep scheduler: inputs are episodic volume, contradiction
  load, fragmentation, stale indexes, compute availability.
- C0 replay / activation gate promoted through the organ admission gate:
  real runtime adapter, pinned artifact, preregistered ON/OFF benefit test.
- Replay output is limited to typed proposals into the belief layer (depends
  on W12).

### Acceptance

- Seeded long-run consolidation test (dialogue_soak regime).
- ON/OFF benefit test recorded before activation.

---

## W14 — Dream pipeline and autonomous self-domain mutation

### Why

`MutationDomain::SelfModel` is a boundary, not a self-model. This wave opens
it under operator decisions: autonomous, rate-limited, fully audited.

### Scope

- Dream pipeline: selected episodes → replay/recombination →
  `DreamHypothesis[]` → evidence retrieval / consistency evaluation →
  `MemoryProposal` / `SelfProposal` / `NO_OP` → Mutation Policy. Dream content
  is permanently labeled internally generated and can never commit directly.
- `MutationDomain::SelfModel` accepted by a conservative, **autonomous**
  mutation policy: rate limits, bounded magnitude per window, automatic
  rollback on continuity-regression signals, audit for every application.
- Reconsolidation axis: adopt update-vs-differentiation judged by
  prediction error / contradiction magnitude (docs
  `hourly-blindspot-surveys/2026-09-20-07-00-07.md`), not similarity alone.

### Acceptance

- Fail-closed tests: dream output cannot write canonical state directly.
- All-rejection paths of the self mutation policy exercised.
- Continuity suite (identity recall, value consistency) before/after
  comparison on seeded scenarios.

---

## W15 — Multi-writer / split-brain resistance

### Why

Writer-epoch fencing is the phase-1 stand-in for node fencing.

### Scope

- Handoff protocol between writers; stale-write quarantine; split detection
  via lineage receipts.
- Concurrency review of eager invalidation against the W12 belief graph.

### Acceptance

- Split-brain reproduction test (two concurrent activations are exclusive).
- Partition-rejoin recovery test.

---

## Standing rules

- Every wave keeps `cargo test --workspace` green; learned components pass
  the organ admission gate (real adapter, pinned artifact, preregistered
  ON/OFF benefit test).
- Fail-closed boundaries (provenance, continuity, single-writer) are tested
  explicitly in every wave that touches them.
- Task-plane delegation of wave implementation follows the self-improvement
  path: isolated worktree, operator-configured tests, apply only on success.

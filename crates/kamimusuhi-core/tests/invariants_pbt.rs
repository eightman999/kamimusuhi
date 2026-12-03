use kamimusuhi_core::c0::{
    GateDecision, ImprovementKind, ImprovementProposal, OperativeParams, ProposalStatus,
    TurnMetrics, compare_replay, gate_decision,
};
use kamimusuhi_core::continuity::{ExpectedHead, Generation, WriterEpoch, WriterIdentity};
use kamimusuhi_core::domain_separation::{SeparationContext, check_domain_separation};
use kamimusuhi_core::evidence::{EvidenceFacts, EvidenceKind, EvidenceSnapshot};
use kamimusuhi_core::genome::{Genome, Phenotype};
use kamimusuhi_core::ids::{
    BootId, C0ProposalId, CommitId, EvidenceId, IndividualId, MemoryId, NodeId, PolicyVersion,
    ProposalId, ResourceId,
};
use kamimusuhi_core::memory::{LifecycleState, StateRecordFacts};
use kamimusuhi_core::mutation::{MutationDomain, MutationOperation, MutationProposal, OriginClass};
use kamimusuhi_core::persona::{DevelopmentalDisposition, PersonaEnvelope};
use kamimusuhi_core::resources::{ResourceDescriptor, ResourceKind, ResourceSlot};
use kamimusuhi_core::routing::{
    CostClass, HealthState, LatencyClass, LocalityClass, Modality, Precedence, QualityTier,
    ResourceCapabilities, Router, RoutingCandidate, RoutingReason, RoutingRequest, RuleRouter,
    TaskClass,
};
use kamimusuhi_core::time::UtcTimestamp;
use kamimusuhi_core::workspace::AuthorityClass;
use proptest::prelude::*;
use serde_json::json;

fn sample_param_proposal() -> ImprovementProposal {
    ImprovementProposal {
        proposal_id: C0ProposalId::from_u128(1),
        individual_id: IndividualId::from_u128(1),
        kind: ImprovementKind::RetrievalUpdate,
        target: "retrieval.history_messages".to_owned(),
        target_key: None,
        old_value: None,
        proposed_value: json!(12),
        evidence_refs: vec![EvidenceId::from_u128(1)],
        expected_effect: None,
        risk: None,
        confidence: Some(0.8),
        status: ProposalStatus::Pending,
        rejection_reason: None,
        reflection_id: None,
        created_at: UtcTimestamp::from_unix_millis(1_700_000_000_000),
        decided_at: None,
        activation_seq: None,
    }
}

fn sample_candidate(slot_name: &str, id: u128) -> RoutingCandidate {
    RoutingCandidate {
        slot: ResourceSlot::new(slot_name),
        descriptor: ResourceDescriptor {
            resource_id: ResourceId::from_u128(id),
            name: slot_name.to_owned(),
            kind: ResourceKind::Generation,
            adapter: "test".to_owned(),
            version: "1".to_owned(),
            read_only: true,
            capabilities: ResourceCapabilities {
                locality: LocalityClass::LocalHost,
                precedence: Precedence::Ordinary,
                modalities: [Modality::Text].into_iter().collect(),
                context_capacity: 8_192,
                latency: LatencyClass::Fast,
                cost: CostClass::Free,
                quality: QualityTier::Standard,
                health: HealthState::Healthy,
            },
        },
    }
}

fn sample_mutation_proposal(
    individual: IndividualId,
    domain: MutationDomain,
    operation: MutationOperation,
    evidence_refs: Vec<EvidenceId>,
    supersedes: Option<MemoryId>,
) -> MutationProposal {
    MutationProposal {
        proposal_id: ProposalId::from_u128(100),
        individual_id: individual,
        domain,
        operation,
        subject_key: Some("user:pref".to_owned()),
        candidate: json!({ "preference": "tea" }),
        expected_head: ExpectedHead {
            commit_id: CommitId::from_u128(10),
            generation: Generation(3),
        },
        evidence_refs,
        supersedes,
        origin_class: OriginClass::Reported,
        derivation: None,
        requested_by: WriterIdentity {
            node_id: NodeId::from_u128(7),
            boot_id: BootId::from_u128(8),
            writer_epoch: WriterEpoch(2),
        },
        policy_version: PolicyVersion(0),
        idempotency_key: "pbt-key".to_owned(),
        created_at: UtcTimestamp::from_unix_millis(0),
    }
}

proptest! {
    /// Regression PBT for commit b0d8b2c: DevelopmentalDisposition must degrade
    /// deterministically to `canonical_baseline` unless connected, fresh, and all
    /// three metrics are finite numbers in [0.0, 1.0].
    #[test]
    fn prop_developmental_disposition_degrades_on_invalid_mio(
        connected in any::<bool>(),
        fresh in any::<bool>(),
        homeostasis in prop::option::of(-2.0f64..3.0f64),
        recovery in prop::option::of(-2.0f64..3.0f64),
        active in prop::option::of(-2.0f64..3.0f64),
    ) {
        let mut metrics = serde_json::Map::new();
        if let Some(v) = homeostasis {
            metrics.insert("homeostasis_score".to_owned(), json!(v));
        }
        if let Some(v) = recovery {
            metrics.insert("disturbance_recovery_score".to_owned(), json!(v));
        }
        let mut summary = serde_json::Map::new();
        if let Some(v) = active {
            summary.insert("active_fraction".to_owned(), json!(v));
        }

        let obs = json!({
            "connection": if connected { "connected" } else { "disconnected" },
            "evaluation_freshness": if fresh { "recent_record" } else { "stale" },
            "snapshot": {
                "evaluation": {
                    "metrics": metrics,
                    "summary": summary,
                }
            }
        });

        let envelope = PersonaEnvelope {
            mio_observation: Some(obs),
            ..PersonaEnvelope::default()
        };
        let disposition = DevelopmentalDisposition::project(&envelope);

        let all_valid = connected
            && fresh
            && homeostasis.is_some_and(|v| (0.0..=1.0).contains(&v))
            && recovery.is_some_and(|v| (0.0..=1.0).contains(&v))
            && active.is_some_and(|v| (0.0..=1.0).contains(&v));

        prop_assert_eq!(disposition.authority, AuthorityClass::ExternalMaterial);
        if all_valid {
            prop_assert_eq!(disposition.projection_source, "mio_phenotype_projected");
        } else {
            prop_assert_eq!(disposition.projection_source, "canonical_baseline");
            prop_assert_eq!(disposition.homeostasis_register, "baseline");
            prop_assert_eq!(disposition.adaptability_bias, "baseline");
            prop_assert_eq!(disposition.activity_level, "baseline");
        }
    }

    /// Implicit invariant #2: non-finite metrics (NaN / Inf) must never produce
    /// `GateDecision::Accept`.
    #[test]
    fn prop_c0_gate_never_accepts_non_finite_metrics(
        baseline_rep in 0.0f64..=1.0f64,
        bad_kind in 0u8..3u8,
    ) {
        let bad = match bad_kind {
            0 => f64::NAN,
            1 => f64::INFINITY,
            _ => f64::NEG_INFINITY,
        };
        let baseline = vec![TurnMetrics {
            repetition_ratio: baseline_rep,
            retrieval_missed: false,
            unsupported_marker_count: 0,
            memories_surfaced: 1,
            response_chars: 100,
            length_deviation: None,
        }];
        let candidate = vec![TurnMetrics {
            repetition_ratio: bad,
            retrieval_missed: false,
            unsupported_marker_count: 0,
            memories_surfaced: 1,
            response_chars: 100,
            length_deviation: None,
        }];
        let report = compare_replay(&baseline, &candidate);
        let decision = gate_decision(&sample_param_proposal(), &report);
        prop_assert!(
            matches!(decision, GateDecision::Reject { .. }),
            "non-finite metric ({}) was accepted: {:?}",
            bad,
            decision
        );
    }

    /// Implicit invariant #7: `check_domain_separation` must depend ONLY on
    /// `proposal.evidence_refs` (never on uncited facts in the shared snapshot).
    #[test]
    fn prop_domain_separation_ignores_uncited_snapshot_facts(
        extra_count in 1usize..5usize,
    ) {
        let individual = IndividualId::from_u128(1);
        let cited_library = EvidenceId::from_u128(10);
        let mut facts = vec![EvidenceFacts::standalone(
            cited_library,
            individual,
            EvidenceKind::LibraryExcerpt,
            OriginClass::Reported,
        )];
        for i in 0..extra_count {
            facts.push(EvidenceFacts::standalone(
                EvidenceId::from_u128(100 + i as u128),
                individual,
                EvidenceKind::UserUtterance,
                OriginClass::Reported,
            ));
        }
        let snapshot = EvidenceSnapshot::new(facts);
        let proposal = sample_mutation_proposal(
            individual,
            MutationDomain::Relationship,
            MutationOperation::Fact,
            vec![cited_library],
            None,
        );
        let ctx = SeparationContext {
            evidence: snapshot,
            supersedes_target: None,
        };
        prop_assert!(
            check_domain_separation(&proposal, &ctx).is_err(),
            "Relationship proposal citing only LibraryExcerpt bypassed domain separation via uncited UserUtterance"
        );
    }

    /// Implicit invariant #3: `OperativeParams::set` must reject out-of-bounds
    /// values that `OperativeParams::check` rejects.
    #[test]
    fn prop_operative_params_set_enforces_bounds(
        v in prop_oneof![-1_000_000i64..=0i64, 10_000i64..=1_000_000i64],
    ) {
        let mut params = OperativeParams::default();
        let key = "retrieval.history_messages";
        let val = json!(v);
        if OperativeParams::check(key, &val).is_err() {
            prop_assert!(
                params.set(key, val).is_err(),
                "OperativeParams::set accepted out-of-bounds value {} for {}",
                v,
                key
            );
        }
    }

    /// Implicit invariant #15: `Genome::Display` must never panic on arbitrary
    /// UTF-8 `hash` contents.
    #[test]
    fn prop_genome_display_never_panics_on_arbitrary_utf8_hash(
        hash in ".{0,64}",
    ) {
        let mut genome = Genome::with_id("gen-pbt");
        genome.hash = hash;
        let rendered = format!("{genome}");
        prop_assert!(rendered.starts_with("gen-pbt "));
    }

    /// Implicit invariant #4: `Phenotype::reflection_interval` must not wrap or
    /// truncate below `configured_turns` when `reflection_interval_scale >= 1.0`.
    #[test]
    fn prop_phenotype_reflection_interval_no_u32_truncation(
        turns in (u32::MAX / 2)..=u32::MAX,
    ) {
        let genome = Genome::with_id("gen-pbt");
        let mut phenotype = Phenotype::from_genome(&genome);
        phenotype.reflection_interval_scale = 1.5;
        let interval = phenotype.reflection_interval(turns);
        prop_assert!(
            interval >= turns,
            "reflection_interval({}) truncated to {} with scale 1.5",
            turns,
            interval
        );
    }

    /// Implicit invariant #16: `UtcTimestamp::from_rfc3339` must reject invalid
    /// calendar dates (e.g. Feb 30, Apr 31) and round-trip valid 4-digit years.
    #[test]
    fn prop_utc_timestamp_roundtrip_and_calendar_validity(
        year in 1970i64..=2500i64,
        month in 1u32..=12u32,
        day in 1u32..=31u32,
        hour in 0u32..=23u32,
        minute in 0u32..=59u32,
        second in 0u32..=59u32,
        millis in 0u32..=999u32,
    ) {
        let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
        let max_day = match month {
            2 if is_leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let text = format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
        );
        let parsed = UtcTimestamp::from_rfc3339(&text);
        if day > max_day {
            prop_assert!(
                parsed.is_none(),
                "invalid calendar date {} was accepted as {:?}",
                text,
                parsed
            );
        } else {
            let ts = parsed.expect("valid RFC3339 date should parse");
            prop_assert_eq!(ts.to_rfc3339(), text);
        }
    }

    /// Implicit invariant #8: `RuleRouter::route` must mark strictly one
    /// candidate as `RoutingReason::Selected` even when duplicate slots appear.
    #[test]
    fn prop_rule_router_single_selected_verdict(
        dup_count in 2usize..5usize,
    ) {
        let router = RuleRouter;
        let request = RoutingRequest::interactive(TaskClass::Generate, 1_024);
        let candidates: Vec<_> = (0..dup_count)
            .map(|i| sample_candidate("slot-a", (i + 1) as u128))
            .collect();
        let decision = router.route(&request, &candidates).expect("should select");
        let selected_count = decision
            .considered
            .iter()
            .filter(|v| v.reason == RoutingReason::Selected)
            .count();
        prop_assert_eq!(
            selected_count,
            1,
            "expected exactly 1 Selected verdict, got {}: {:?}",
            selected_count,
            decision.considered
        );
    }
}

#[test]
fn domain_separation_rejects_mismatched_supersedes_target_id() {
    let individual = IndividualId::from_u128(1);
    let cited = EvidenceId::from_u128(10);
    let expected_target = MemoryId::from_u128(70);
    let wrong_target = MemoryId::from_u128(71);

    let proposal = sample_mutation_proposal(
        individual,
        MutationDomain::Relationship,
        MutationOperation::Correction,
        vec![cited],
        Some(expected_target),
    );
    let ctx = SeparationContext {
        evidence: EvidenceSnapshot::new(vec![EvidenceFacts::standalone(
            cited,
            individual,
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
        )]),
        supersedes_target: Some(StateRecordFacts {
            state_record_id: wrong_target,
            individual_id: individual,
            domain: MutationDomain::Relationship,
            subject_key: Some("user:pref".to_owned()),
            lifecycle_state: LifecycleState::Active,
        }),
    };
    assert!(
        check_domain_separation(&proposal, &ctx).is_err(),
        "Correction accepted mismatched supersedes_target.state_record_id"
    );
}

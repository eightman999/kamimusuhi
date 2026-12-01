//! Wave 9 property checks for the ETRIEL-inspired verification cascade,
//! claims ledger and closed-doors registry.
//!
//! Failure persistence is disabled on every runner: a counterexample must not
//! leave a regression file behind in a working tree that only owns these
//! sources.

use std::collections::BTreeSet;

use kamimusuhi_core::verification_cascade::{
    AuthorTier, CascadeError, ClaimEntry, ClaimsLedger, ClosedDoorEntry, ClosedDoorsRegistry,
    NoveltyStatus, StageCheck, VerbatimSource, VerificationCascade, VerificationStage,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

fn runner() -> TestRunner {
    TestRunner::new(Config {
        failure_persistence: None,
        ..Config::default()
    })
}

fn arb_stage() -> impl Strategy<Value = VerificationStage> {
    prop_oneof![
        Just(VerificationStage::AdversarialSameFamily),
        Just(VerificationStage::CrossFamily),
        Just(VerificationStage::Confirmation),
        Just(VerificationStage::IndependentVerifier),
        Just(VerificationStage::DeterministicKernel),
    ]
}

fn arb_author_tier() -> impl Strategy<Value = AuthorTier> {
    prop_oneof![
        Just(AuthorTier::SelfReported),
        Just(AuthorTier::PeerReviewed),
        Just(AuthorTier::CrossFamily),
        Just(AuthorTier::Independent),
        Just(AuthorTier::Deterministic),
    ]
}

fn arb_novelty() -> impl Strategy<Value = NoveltyStatus> {
    prop_oneof![
        Just(NoveltyStatus::Unassessed),
        Just(NoveltyStatus::Novel),
        Just(NoveltyStatus::Incremental),
        Just(NoveltyStatus::Known),
    ]
}

fn family_for(stage: VerificationStage) -> &'static str {
    match stage {
        VerificationStage::AdversarialSameFamily => "family-a",
        VerificationStage::CrossFamily => "family-b",
        VerificationStage::Confirmation
        | VerificationStage::IndependentVerifier
        | VerificationStage::DeterministicKernel => "family-c",
    }
}

fn passing_check(stage: VerificationStage) -> StageCheck {
    StageCheck::new(
        stage,
        format!("verifier-{stage}"),
        family_for(stage),
        true,
        "sha256:evidence",
        "passed",
    )
}

fn failing_check(stage: VerificationStage) -> StageCheck {
    StageCheck::new(
        stage,
        format!("verifier-{stage}"),
        family_for(stage),
        false,
        "sha256:evidence",
        "failed",
    )
}

fn contiguous_checks(count: usize) -> Vec<StageCheck> {
    VerificationStage::ALL
        .into_iter()
        .take(count)
        .map(passing_check)
        .collect()
}

fn valid_source(uri: &str) -> VerbatimSource {
    VerbatimSource::new(uri, "line 1", "verbatim excerpt").expect("valid source")
}

fn is_cross_family_rejection(error: &CascadeError) -> bool {
    matches!(error, CascadeError::CrossFamilySameFamily { .. })
}

fn is_unresolved_failure(error: &CascadeError) -> bool {
    matches!(error, CascadeError::UnresolvedFailure { .. })
}

fn claim_with(id: &str, tier: AuthorTier, checks: Vec<StageCheck>, promoted: bool) -> ClaimEntry {
    ClaimEntry {
        id: id.to_owned(),
        title: "property claim".to_owned(),
        author_tier: tier,
        author_model: "model-x".to_owned(),
        sources: vec![valid_source("https://example.test/source")],
        checks,
        unverified_scope: Vec::new(),
        novelty: NoveltyStatus::Novel,
        promoted,
    }
}

fn arb_door_entry() -> impl Strategy<Value = ClosedDoorEntry> {
    (
        "[A-Za-z0-9][A-Za-z0-9 _-]{0,11}",
        "[A-Za-z0-9][A-Za-z0-9 _-]{0,11}",
        "[A-Za-z0-9][A-Za-z0-9 _-]{0,19}",
        "[A-Za-z0-9][A-Za-z0-9 _-]{0,19}",
        0u64..1_000_000,
    )
        .prop_map(
            |(target, approach, cause_of_death, retry_condition, recorded_at_epoch)| {
                ClosedDoorEntry {
                    target,
                    approach,
                    cause_of_death,
                    retry_condition,
                    recorded_at_epoch,
                }
            },
        )
}

#[test]
fn unverified_claims_never_earn_fitness() {
    let strategy = (
        "[a-z]{1,12}",
        any::<String>(),
        "[A-Za-z0-9_-]{0,16}",
        arb_author_tier(),
        arb_novelty(),
        0usize..=5,
        prop::collection::vec("[A-Za-z0-9 _-]{0,16}", 0..=3),
        any::<bool>(),
    );
    runner()
        .run(
            &strategy,
            |(id, title, author_model, tier, novelty, check_count, scope, with_sources)| {
                let claim = ClaimEntry {
                    id: id.clone(),
                    title,
                    author_tier: tier,
                    author_model,
                    sources: if with_sources {
                        vec![valid_source("https://example.test/unverified")]
                    } else {
                        Vec::new()
                    },
                    checks: contiguous_checks(check_count),
                    unverified_scope: scope,
                    novelty,
                    promoted: false,
                };
                let mut ledger = ClaimsLedger::new();
                ledger.insert(claim).expect("claim is structurally valid");
                prop_assert_eq!(ledger.verified_fitness(&id), 0.0);
                Ok(())
            },
        )
        .expect("an unpromoted claim must never score");
}

#[test]
fn self_reported_claims_never_earn_fitness() {
    let strategy = ("[a-z]{1,12}", 0usize..=5, any::<bool>(), any::<String>());
    runner()
        .run(&strategy, |(id, check_count, promoted, title)| {
            let claim = ClaimEntry {
                id: id.clone(),
                title,
                author_tier: AuthorTier::SelfReported,
                author_model: "self".to_owned(),
                sources: vec![valid_source("https://example.test/self")],
                checks: contiguous_checks(check_count),
                unverified_scope: Vec::new(),
                novelty: NoveltyStatus::Unassessed,
                promoted,
            };
            let mut ledger = ClaimsLedger::new();
            ledger.insert(claim).expect("claim is structurally valid");
            prop_assert_eq!(ledger.verified_fitness(&id), 0.0);
            Ok(())
        })
        .expect("a self-reported claim must never score");
}

#[test]
fn cross_family_never_accepts_the_adversarial_family() {
    runner()
        .run(&"[A-Za-z0-9 _-]{0,16}", |family| {
            let mut cascade = VerificationCascade::new();
            cascade
                .record(StageCheck::new(
                    VerificationStage::AdversarialSameFamily,
                    "verifier-a",
                    family.as_str(),
                    true,
                    "sha256:a",
                    "baseline",
                ))
                .expect("adversarial baseline");
            let before = cascade.len();

            let error = cascade
                .record(StageCheck::new(
                    VerificationStage::CrossFamily,
                    "verifier-b",
                    family.as_str(),
                    true,
                    "sha256:b",
                    "same family",
                ))
                .expect_err("the same family must fail closed");
            prop_assert!(is_cross_family_rejection(&error));
            prop_assert_eq!(cascade.len(), before);

            let variant = format!("  {}  ", family.to_ascii_uppercase());
            let error = cascade
                .record(StageCheck::new(
                    VerificationStage::CrossFamily,
                    "verifier-b",
                    variant,
                    true,
                    "sha256:b",
                    "case variant",
                ))
                .expect_err("case and whitespace variants must fail closed");
            prop_assert!(is_cross_family_rejection(&error));
            prop_assert_eq!(cascade.len(), before);

            let different = format!("{family}-other");
            cascade
                .record(StageCheck::new(
                    VerificationStage::CrossFamily,
                    "verifier-b",
                    different,
                    true,
                    "sha256:b",
                    "different family",
                ))
                .expect("a genuinely different family is accepted");
            Ok(())
        })
        .expect("cross-family checks must never reuse the adversarial family");
}

#[test]
fn a_failed_stage_always_blocks_promotion() {
    let strategy = (0usize..5, arb_stage());
    runner()
        .run(&strategy, |(fail_index, required)| {
            let stage = VerificationStage::ALL[fail_index];
            let mut checks = contiguous_checks(fail_index);
            checks.push(failing_check(stage));
            let id = format!("claim-{fail_index}");
            let claim = claim_with(&id, AuthorTier::PeerReviewed, checks, false);

            let mut ledger = ClaimsLedger::new();
            ledger.insert(claim).expect("claim is structurally valid");
            let error = ledger
                .promote(&id, required)
                .expect_err("a failed stage must block promotion");
            prop_assert!(is_unresolved_failure(&error));
            prop_assert!(!ledger.claim(&id).expect("claim exists").promoted);
            prop_assert_eq!(ledger.verified_fitness(&id), 0.0);
            Ok(())
        })
        .expect("an unresolved failure must always block promotion");
}

#[test]
fn verified_fitness_is_monotonic_and_bounded() {
    runner()
        .run(&(0usize..=5), |prefix| {
            let id = "claim-monotonic";
            let mut ledger = ClaimsLedger::new();
            ledger
                .insert(claim_with(id, AuthorTier::PeerReviewed, Vec::new(), true))
                .expect("claim is structurally valid");

            let mut previous = 0.0;
            for stage in VerificationStage::ALL.into_iter().take(prefix) {
                ledger
                    .record_check(id, passing_check(stage))
                    .expect("contiguous passing check");
                let fitness = ledger.verified_fitness(id);
                prop_assert!(fitness.is_finite());
                prop_assert!((0.0..=1.0).contains(&fitness));
                prop_assert!(fitness >= previous);
                prop_assert!((fitness - stage.weight()).abs() <= 1e-12);
                prop_assert_eq!(ledger.verified_fitness(id), fitness);
                previous = fitness;
            }

            if prefix == 0 {
                prop_assert_eq!(ledger.verified_fitness(id), 0.0);
            }
            if prefix == VerificationStage::ALL.len() {
                prop_assert_eq!(ledger.verified_fitness(id), 1.0);
            }
            Ok(())
        })
        .expect("fitness must only grow with contiguous passed stages");
}

#[test]
fn closed_doors_are_deterministic_deduplicated_and_reopenable() {
    let strategy = prop::collection::vec(arb_door_entry(), 1..=8);
    runner()
        .run(&strategy, |entries| {
            let mut registry = ClosedDoorsRegistry::new();
            for entry in &entries {
                registry.record(entry.clone()).expect("valid entry");
            }

            let expected_keys: BTreeSet<(String, String)> = entries
                .iter()
                .map(|entry| {
                    (
                        entry.target.trim().to_lowercase(),
                        entry.approach.trim().to_lowercase(),
                    )
                })
                .collect();
            prop_assert_eq!(registry.len(), expected_keys.len());

            let first_pass: Vec<(String, String)> = registry
                .entries()
                .map(|entry| (entry.target.clone(), entry.approach.clone()))
                .collect();
            let second_pass: Vec<(String, String)> = registry
                .entries()
                .map(|entry| (entry.target.clone(), entry.approach.clone()))
                .collect();
            prop_assert_eq!(&first_pass, &second_pass);

            for entry in &entries {
                prop_assert!(
                    registry
                        .should_skip(&entry.target, &entry.approach)
                        .is_some()
                );
            }

            let probe = &entries[0];
            let by_query = registry.search(&probe.target);
            prop_assert!(!by_query.is_empty());
            prop_assert_eq!(&by_query, &registry.search(&probe.target));
            let upper = probe.target.to_ascii_uppercase();
            prop_assert_eq!(registry.search(&upper).len(), by_query.len());

            let keyword = probe
                .cause_of_death
                .split_whitespace()
                .next()
                .unwrap_or("x");
            prop_assert!(!registry.search(keyword).is_empty());

            let mut duplicate = probe.clone();
            duplicate.target = format!("  {}  ", probe.target.to_ascii_uppercase());
            duplicate.approach = format!(" {} ", probe.approach.to_ascii_uppercase());
            duplicate.cause_of_death = "re-recorded".to_owned();
            registry.record(duplicate).expect("valid duplicate");
            prop_assert_eq!(registry.len(), expected_keys.len());
            let found = registry
                .should_skip(&probe.target, &probe.approach)
                .expect("door is still closed");
            prop_assert_eq!(&found.cause_of_death, "re-recorded");

            let removed = registry
                .reopen(
                    &format!(" {} ", probe.target.to_ascii_uppercase()),
                    &format!(" {} ", probe.approach.to_ascii_uppercase()),
                    "retry condition met",
                )
                .expect("valid reopen")
                .expect("entry exists");
            prop_assert_eq!(removed.cause_of_death, "re-recorded");
            prop_assert!(
                registry
                    .should_skip(&probe.target, &probe.approach)
                    .is_none()
            );
            prop_assert!(
                registry
                    .reopen(&probe.target, &probe.approach, "again")
                    .expect("valid reopen")
                    .is_none()
            );

            registry.record(probe.clone()).expect("valid re-record");
            prop_assert!(
                registry
                    .should_skip(&probe.target, &probe.approach)
                    .is_some()
            );
            Ok(())
        })
        .expect("closed doors must be deterministic, deduplicated and reopenable");
}

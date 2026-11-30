//! Property tests for Wave 5 self-diagnosis and sleep/replay contracts.

use kamimusuhi_core::self_diagnose::{
    CognitiveMode, FailureKind, FailureTelemetry, ProposalOriginMode, SleepScheduleInput,
    SleepScheduler,
};
use proptest::prelude::*;

const OPERATOR_ONLY: [FailureKind; 4] = [
    FailureKind::ProviderAuthExpired,
    FailureKind::PortInUseByOther,
    FailureKind::OutOfMemory,
    FailureKind::Unknown,
];

const REPAIRABLE: [FailureKind; 5] = [
    FailureKind::SqliteLockOrWal,
    FailureKind::CorruptDerivedCache,
    FailureKind::McpProcessCrash,
    FailureKind::ProviderRateLimited,
    FailureKind::NasUnmounted,
];

fn arbitrary_telemetry() -> impl Strategy<Value = FailureTelemetry> {
    (
        any::<String>(),
        any::<Option<i32>>(),
        any::<String>(),
        any::<String>(),
    )
        .prop_map(
            |(component, exit_code, stderr, log_tail)| FailureTelemetry {
                component,
                exit_code,
                stderr,
                log_tail,
            },
        )
}

fn punctuation_noise() -> impl Strategy<Value = String> {
    proptest::string::string_regex(r"\W{0,24}").expect("punctuation-only regex is valid")
}

fn operator_signal() -> impl Strategy<Value = (FailureKind, &'static str)> {
    prop_oneof![
        Just((FailureKind::OutOfMemory, "out of memory")),
        Just((FailureKind::ProviderAuthExpired, "unauthorized")),
        Just((FailureKind::PortInUseByOther, "address already in use")),
        Just((FailureKind::Unknown, "unclassified gadget wobble")),
    ]
}

fn any_origin_mode() -> impl Strategy<Value = ProposalOriginMode> {
    prop_oneof![
        Just(ProposalOriginMode::Awake),
        Just(ProposalOriginMode::Background),
        Just(ProposalOriginMode::Sleep),
        Just(ProposalOriginMode::Dream),
    ]
}

fn is_operator_only(kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::ProviderAuthExpired
            | FailureKind::PortInUseByOther
            | FailureKind::OutOfMemory
            | FailureKind::Unknown
    )
}

#[test]
fn kind_table_keeps_operator_only_classes_unrepairable() {
    for kind in OPERATOR_ONLY {
        assert!(
            kind.safe_auto_repair().is_none(),
            "{kind} must not have an automatic repair"
        );
        assert!(kind.requires_operator(), "{kind} must require an operator");
    }
    for kind in REPAIRABLE {
        assert!(
            kind.safe_auto_repair().is_some(),
            "{kind} should have a no-worse repair"
        );
        assert!(
            !kind.requires_operator(),
            "{kind} should not require an operator"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn arbitrary_operator_classes_never_emit_a_safe_repair(
        telemetry in arbitrary_telemetry(),
    ) {
        let diagnosis = telemetry.diagnose();
        if is_operator_only(diagnosis.kind) {
            prop_assert!(
                diagnosis.safe_auto_repair.is_none(),
                "{} produced an automatic repair",
                diagnosis.kind
            );
            prop_assert!(
                diagnosis.requires_operator,
                "{} did not require an operator",
                diagnosis.kind
            );
        }
        prop_assert_eq!(
            diagnosis.requires_operator,
            diagnosis.safe_auto_repair.is_none()
        );
    }

    #[test]
    fn operator_signals_are_classified_exactly_without_auto_repair(
        (expected, trigger) in operator_signal(),
        prefix in punctuation_noise(),
        suffix in punctuation_noise(),
    ) {
        let telemetry = FailureTelemetry {
            component: format!("{prefix}worker{suffix}"),
            exit_code: None,
            stderr: format!("{prefix}{trigger}{suffix}"),
            log_tail: String::new(),
        };
        let diagnosis = telemetry.diagnose();

        prop_assert_eq!(diagnosis.kind, expected);
        prop_assert!(diagnosis.safe_auto_repair.is_none());
        prop_assert!(diagnosis.requires_operator);
    }

    #[test]
    fn p0_always_preempts_to_wake_with_zero_replay(
        idle_secs in any::<u64>(),
        consolidation_debt in any::<f64>(),
        remaining_budget_ms in any::<u64>(),
    ) {
        let input = SleepScheduleInput {
            idle_secs,
            consolidation_debt,
            p0_active: true,
            remaining_budget_ms,
        };
        let decision = SleepScheduler::new().next_mode(&input);

        prop_assert_eq!(decision.mode, CognitiveMode::Wake);
        prop_assert_eq!(decision.max_replay_items, 0);
    }

    #[test]
    fn no_proposal_origin_may_write_canonical_state(
        origin in any_origin_mode(),
    ) {
        prop_assert!(!origin.may_write_canonical_directly());
    }

    #[test]
    fn classification_is_deterministic_on_arbitrary_utf8(
        telemetry in arbitrary_telemetry(),
    ) {
        let first = telemetry.diagnose();
        let second = telemetry.diagnose();

        prop_assert_eq!(&first, &second);
    }

    #[test]
    fn scheduling_is_deterministic_on_arbitrary_inputs(
        idle_secs in any::<u64>(),
        consolidation_debt in any::<f64>(),
        p0_active in any::<bool>(),
        remaining_budget_ms in any::<u64>(),
    ) {
        let input = SleepScheduleInput {
            idle_secs,
            consolidation_debt,
            p0_active,
            remaining_budget_ms,
        };

        let scheduler = SleepScheduler::new();
        prop_assert_eq!(
            scheduler.next_mode(&input),
            scheduler.next_mode(&input)
        );
    }
}

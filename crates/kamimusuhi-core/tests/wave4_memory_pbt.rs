use kamimusuhi_core::failure_recall::{
    ErrorSignature, FailureCase, ToolOutcome, extract_error_signature, format_failure_hints,
};
use kamimusuhi_core::heat_policy::{
    HEAT_FLOOR, HEAT_MAX, S_BASE_SECONDS, apply_usage_feedback, live_heat, stability_seconds,
};
use proptest::prelude::*;
use proptest::test_runner::Config as ProptestConfig;

/// Keep failures in memory only: the suite must never write persistence files.
fn pbt_config() -> ProptestConfig {
    ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

const GENERIC_NOISE: &[&str] = &[
    "error", "failed", "failure", "file", "path", "timeout", "null", "true", "false",
];

#[test]
fn constants_values() {
    assert_eq!(S_BASE_SECONDS, 21_600.0);
    assert_eq!(HEAT_MAX, 4.0);
    assert_eq!(HEAT_FLOOR, 0.05);
}

#[test]
fn stability_nan_inf_fallback() {
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(stability_seconds(0, v, 1.0), S_BASE_SECONDS);
        assert_eq!(stability_seconds(0, 1.0, v), S_BASE_SECONDS);
        assert_eq!(stability_seconds(7, v, v), S_BASE_SECONDS);
    }
    assert!(stability_seconds(0, 1.0, 1.0).is_finite());
    assert!(stability_seconds(0, 1.0, 1.0) >= 1.0);
}

#[test]
fn reinforcement_intersection_only() {
    let injected = vec![1, 2, 3, 4];
    let used = vec![2, 4, 9];
    let fb = apply_usage_feedback(&injected, Some(&used));
    assert_eq!(fb.reinforce, vec![2, 4]);
    assert_eq!(fb.cool, vec![1, 3]);
    assert!(!fb.reinforce.contains(&9));
}

#[test]
fn reinforcement_none_neutral() {
    let injected = vec![1, 2, 3];
    let fb = apply_usage_feedback(&injected, None);
    assert!(fb.reinforce.is_empty());
    assert!(fb.cool.is_empty());
}

#[test]
fn ok_never_triggers() {
    assert!(extract_error_signature(&ToolOutcome::Ok).is_none());
}

#[test]
fn failed_triggers() {
    let outcome = ToolOutcome::Failed {
        tool_name: "read_file".into(),
        error_kind: "IoError".into(),
        detail: "ENOENT no such file".into(),
    };
    let sig = extract_error_signature(&outcome).unwrap();
    assert!(!sig.tokens.is_empty());
    assert!(sig.tokens.iter().any(|t| t == "IoError" || t == "ENOENT"));
}

proptest! {
    #![proptest_config(pbt_config())]

    #[test]
    fn stability_finite_for_finite_inputs(
        use_count in 0u32..10_000u32,
        type_multiplier in -10.0f64..10.0f64,
        valence in -10.0f64..10.0f64,
    ) {
        let s = stability_seconds(use_count, type_multiplier, valence);
        prop_assert!(s.is_finite());
        prop_assert!(s >= 1.0);
    }

    #[test]
    fn stability_nan_inf_inputs_are_safe(
        type_multiplier in prop::num::f64::ANY,
        valence in prop::num::f64::ANY,
    ) {
        let s = stability_seconds(u32::MAX, type_multiplier, valence);
        prop_assert!(s.is_finite());
        prop_assert!(s >= 1.0);
    }

    #[test]
    fn stability_monotonic_in_use_count(
        a in 0u32..100u32,
        b in 0u32..100u32,
        type_multiplier in 0.1f64..5.0f64,
        valence in -2.0f64..2.0f64,
    ) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        prop_assert!(stability_seconds(hi, type_multiplier, valence)
            >= stability_seconds(lo, type_multiplier, valence));
    }

    #[test]
    fn stability_grows_logarithmically_not_linearly(
        n in 1u32..(u32::MAX / 2),
        type_multiplier in 0.1f64..5.0f64,
    ) {
        let s_n = stability_seconds(n, type_multiplier, 0.0);
        let s_2n = stability_seconds(n.saturating_mul(2), type_multiplier, 0.0);
        // ln(2n+1) - ln(n+1) < ln(2): doubling use adds at most one base
        // window times ln(2), regardless of how large `n` already is. A linear
        // model would instead add an amount proportional to `n`.
        let bound = S_BASE_SECONDS * 2.0f64.ln() * type_multiplier + 1e-6;
        prop_assert!(s_2n >= s_n - 1e-6);
        prop_assert!(s_2n - s_n <= bound);
    }

    #[test]
    fn stability_is_far_below_linear_at_huge_counts(
        n in 1_000_000u32..u32::MAX,
        type_multiplier in 0.1f64..5.0f64,
    ) {
        let s = stability_seconds(n, type_multiplier, 0.0);
        // Even with the largest possible use count, the logarithmic window is
        // a handful of base windows rather than millions of them.
        prop_assert!(s < S_BASE_SECONDS * 25.0 * type_multiplier);
        prop_assert!(s < (n as f64) * type_multiplier);
    }

    #[test]
    fn live_heat_nan_safe(
        base in prop::num::f64::ANY,
        elapsed in prop::num::f64::ANY,
        stability in prop::num::f64::ANY,
    ) {
        let h = live_heat(base, elapsed, stability);
        prop_assert!((0.0..=HEAT_MAX).contains(&h));
    }

    #[test]
    fn live_heat_clamped(
        base in -10.0f64..10.0f64,
        elapsed in 0.0f64..1000.0f64,
        stability in 0.0f64..100.0f64,
    ) {
        let h = live_heat(base, elapsed, stability);
        prop_assert!((0.0..=HEAT_MAX).contains(&h));
    }

    #[test]
    fn live_heat_elapsed_monotonic(
        base in 0.0f64..HEAT_MAX,
        e1 in 0.0f64..100.0f64,
        e2 in 0.0f64..100.0f64,
        stability in 1.0f64..50.0f64,
    ) {
        let (lo, hi) = if e1 <= e2 { (e1, e2) } else { (e2, e1) };
        prop_assert!(live_heat(base, hi, stability) <= live_heat(base, lo, stability) + 1e-12);
    }

    #[test]
    fn reinforcement_never_reinforces_non_injected(
        injected in prop::collection::vec(0i32..20, 0..10),
        used in prop::collection::vec(0i32..20, 0..10),
    ) {
        let fb = apply_usage_feedback(&injected, Some(&used));
        for r in &fb.reinforce {
            prop_assert!(injected.contains(r));
            prop_assert!(used.contains(r));
        }
        for c in &fb.cool {
            prop_assert!(injected.contains(c));
            prop_assert!(!used.contains(c));
        }
    }

    #[test]
    fn none_neutral_property(injected in prop::collection::vec(0i32..20, 0..10)) {
        let fb = apply_usage_feedback(&injected, None);
        prop_assert!(fb.reinforce.is_empty());
        prop_assert!(fb.cool.is_empty());
    }

    #[test]
    fn ok_never_triggers_with_prose(prose in ".*") {
        // ToolOutcome::Ok carries no payload: error-like prose can never turn a
        // successful read_file result into a failure trigger.
        let _ = prose;
        prop_assert!(extract_error_signature(&ToolOutcome::Ok).is_none());
    }

    #[test]
    fn signature_is_deterministic_bounded_and_noise_free(
        tool_name in ".*",
        error_kind in ".*",
        detail in ".*",
    ) {
        let outcome = ToolOutcome::Failed {
            tool_name,
            error_kind,
            detail,
        };
        let first = extract_error_signature(&outcome).unwrap();
        let second = extract_error_signature(&outcome).unwrap();
        prop_assert_eq!(&first, &second);
        prop_assert!(first.tokens.len() <= 16);
        for token in &first.tokens {
            let lower = token.to_lowercase();
            prop_assert!(!GENERIC_NOISE.contains(&lower.as_str()));
        }
    }

    #[test]
    fn utf8_budget_no_panic(
        chars in prop::collection::vec(prop::char::any(), 0..64),
        turn in 0usize..200usize,
        case in 0usize..200usize,
    ) {
        let resolution: String = chars.into_iter().collect();
        let fc = FailureCase {
            tool_name: "読み取り".into(),
            error_signature: ErrorSignature { tokens: vec!["E".into()] },
            resolution,
        };
        let out = format_failure_hints(&[fc], turn, case);
        prop_assert!(out.len() <= turn);
        prop_assert!(out.len() <= case);
        prop_assert!(out.is_char_boundary(out.len()));
    }

    #[test]
    fn utf8_budget_multi_case_no_panic(
        resolutions in prop::collection::vec(".*", 0..8),
        turn in 0usize..300usize,
        case in 0usize..100usize,
    ) {
        let cases: Vec<FailureCase> = resolutions
            .into_iter()
            .map(|resolution| FailureCase {
                tool_name: "ツール😢".into(),
                error_signature: ErrorSignature { tokens: vec![] },
                resolution,
            })
            .collect();
        let out = format_failure_hints(&cases, turn, case);
        prop_assert!(out.len() <= turn);
        prop_assert!(out.is_char_boundary(out.len()));
    }
}

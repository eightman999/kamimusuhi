//! Wave 2 safety-net properties for the cost guard and the route gate.
//!
//! These pin the fail-closed and no-panic contracts directly, over generated
//! inputs: NaN/Inf/negative money never reaches a total, extreme cooldowns
//! expire within a bounded horizon, non-streaming outcomes never invent a
//! TTFT, billing bands hold ahead of latency, and counters saturate.

use std::time::{Duration, Instant};

use kamimusuhi_runtime::provider_bench::{AuthSource, CostCaps, CostGuard, ProviderSpec};
use kamimusuhi_runtime::route_gate::{
    BillingClass, ProviderHealth, ProviderStateBook, RouteGate, RouteLane,
};
use proptest::prelude::*;

/// Ids for generated providers. `ProviderSpec::id` is `&'static str`.
const IDS: [&str; 8] = ["p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7"];

/// Horizon the gate falls back to when `now + cooldown` is not representable.
const FALLBACK_HORIZON: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);

fn spec(id: &'static str, billing: BillingClass, private_ok: bool) -> ProviderSpec {
    ProviderSpec {
        id,
        base_url: "https://example.invalid/v1",
        auth: AuthSource::None,
        models: &[],
        extra_headers: &[],
        extra_body: "",
        stream_usage: false,
        accepts_chat_template_kwargs: false,
        key_name: id,
        billing,
        privacy_ok_for_private_memory: private_ok,
        context_limit_tokens: None,
        approx_tpm_limit: None,
        reasoning_suppression: true,
        skip_reason: None,
    }
}

fn billing() -> impl Strategy<Value = BillingClass> {
    prop_oneof![
        Just(BillingClass::Local),
        Just(BillingClass::Subscription),
        Just(BillingClass::FreeTier),
        Just(BillingClass::Metered),
    ]
}

/// Non-finite and negative money values, the inputs that must never pass.
fn invalid_usd() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(f64::NAN),
        Just(f64::INFINITY),
        Just(f64::NEG_INFINITY),
        -1.0f64..-1e-9,
    ]
}

/// Non-finite EWMA values a caller could place in the health table.
fn bad_ewma() -> impl Strategy<Value = f64> {
    prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY)]
}

fn cooldown() -> impl Strategy<Value = Duration> {
    prop_oneof![
        (0u64..=86_400 * 30, 0u32..1_000_000_000).prop_map(|(s, n)| Duration::new(s, n)),
        any::<u64>().prop_map(Duration::from_secs),
        Just(Duration::MAX),
    ]
}

fn near_max_u32() -> impl Strategy<Value = u32> {
    prop_oneof![Just(u32::MAX), (u32::MAX - 8)..=u32::MAX, any::<u32>()]
}

fn caps(request: f64, session: f64) -> CostCaps {
    CostCaps {
        request_usd: request,
        session_usd: session,
        daily_usd: None,
        monthly_usd: None,
    }
}

fn band(billing: BillingClass) -> usize {
    match billing {
        BillingClass::FreeTier => 0,
        BillingClass::Subscription | BillingClass::Local => 1,
        BillingClass::Metered => 2,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // ---- CostGuard -------------------------------------------------------

    /// NaN, Inf, zero and negative spend never move the total, and the total
    /// stays finite. Only finite positive spend is accumulated, in order.
    #[test]
    fn record_cost_ignores_nan_inf_and_non_positive(
        values in prop::collection::vec(
            prop_oneof![
                Just(f64::NAN),
                Just(f64::INFINITY),
                Just(f64::NEG_INFINITY),
                -10.0f64..=0.0,
                1e-9f64..1.0,
            ],
            0..40,
        ),
    ) {
        let mut guard = CostGuard::new(caps(0.02, 1e9), None);
        let mut expected = 0.0f64;
        for value in &values {
            guard.record_cost(*value);
            if value.is_finite() && *value > 0.0 {
                expected += *value;
            }
            prop_assert!(guard.spent_usd().is_finite());
            prop_assert_eq!(guard.spent_usd().to_bits(), expected.to_bits());
        }
    }

    /// A non-finite or negative estimate is refused, whatever the caps.
    #[test]
    fn permit_refuses_invalid_estimates(estimate in invalid_usd()) {
        let guard = CostGuard::new(caps(0.02, 0.50), None);
        prop_assert!(guard.permit(Some(estimate)).is_err());
    }

    /// A non-finite or negative cap refuses every request, including one with
    /// no estimate. Corrupt configuration must not compare its way through.
    #[test]
    fn permit_refuses_when_any_cap_is_invalid(
        bad in invalid_usd(),
        field in 0usize..4,
    ) {
        let mut c = caps(0.02, 0.50);
        c.daily_usd = Some(0.10);
        c.monthly_usd = Some(2.00);
        match field {
            0 => c.request_usd = bad,
            1 => c.session_usd = bad,
            2 => c.daily_usd = Some(bad),
            _ => c.monthly_usd = Some(bad),
        }
        let guard = CostGuard::new(c, None);
        prop_assert!(guard.permit(None).is_err());
        prop_assert!(guard.permit(Some(0.001)).is_err());
    }

    /// With valid inputs the verdict is exactly the two cap comparisons.
    #[test]
    fn permit_matches_caps_for_valid_inputs(
        request in 0.0f64..0.5,
        session in 0.0f64..0.5,
        estimate in 0.0f64..0.5,
    ) {
        let guard = CostGuard::new(caps(request, session), None);
        let allowed = guard.permit(Some(estimate)).is_ok();
        prop_assert_eq!(allowed, estimate <= request && estimate <= session);
    }

    /// Once the session cap refuses an estimate, later spend cannot re-open
    /// it, and spend itself never decreases.
    #[test]
    fn session_cap_refusals_are_monotone(
        session in 0.0f64..1.0,
        steps in prop::collection::vec(0.0f64..0.3, 1..30),
        estimate in 0.0f64..0.5,
    ) {
        // The request cap is never the binding limit in this property.
        let mut guard = CostGuard::new(caps(10.0, session), None);
        let mut previous = 0.0f64;
        let mut refused = false;
        for cost in steps {
            guard.record_cost(cost);
            let spent = guard.spent_usd();
            prop_assert!(spent >= previous);
            previous = spent;
            let verdict = guard.permit(Some(estimate)).is_err();
            if refused {
                prop_assert!(verdict, "a refusal must not reopen as spend grows");
            }
            refused |= verdict;
        }
    }

    // ---- ProviderHealth / RouteGate --------------------------------------

    /// A rate-limit cooldown benches the provider for exactly its length. A
    /// cooldown too long to represent falls back to the bounded horizon. No
    /// duration panics.
    #[test]
    fn cooldown_expiry_is_bounded(cooldown in cooldown()) {
        let gate = RouteGate::default();
        let now = Instant::now();
        let mut health = ProviderStateBook::default();
        health
            .get_mut("limited")
            .observe(false, None, true, None, cooldown, now);
        let specs = [spec("limited", BillingClass::FreeTier, true)];
        let eligible_at = |at: Instant| {
            gate.select(RouteLane::FastChat, &specs, 100, false, &health, at)
                .len()
        };

        if cooldown > Duration::ZERO {
            prop_assert_eq!(eligible_at(now), 0);
        }
        match now.checked_add(cooldown) {
            Some(expiry) => prop_assert_eq!(eligible_at(expiry), 1),
            None => {
                if let Some(horizon) = now.checked_add(FALLBACK_HORIZON) {
                    prop_assert_eq!(eligible_at(horizon), 1);
                }
            }
        }
    }

    /// Extreme retry, latency and cooldown durations never panic, across
    /// mixed successes, failures, 429s and slow samples.
    #[test]
    fn extreme_durations_never_panic(
        extreme in cooldown(),
        steps in prop::collection::vec((any::<bool>(), 0u64..120, any::<bool>(), 0u64..60_000), 1..16),
    ) {
        let gate = RouteGate {
            rate_limit_cooldown: extreme,
            failure_retry_after: extreme,
            latency_retry_after: extreme,
            latency_explore_after: extreme,
            ..RouteGate::default()
        };
        let base = Instant::now();
        let mut health = ProviderStateBook::default();
        let specs = [
            spec("a", BillingClass::FreeTier, true),
            spec("b", BillingClass::Metered, true),
        ];
        for (ok, offset_secs, rate_limited, ttft) in steps {
            let at = base + Duration::from_secs(offset_secs);
            health.get_mut("a").observe(
                ok,
                ok.then_some(ttft),
                rate_limited,
                None,
                gate.rate_limit_cooldown,
                at,
            );
            let _ = gate.select(RouteLane::FastChat, &specs, 2_000, false, &health, at);
            let _ = gate.select(RouteLane::ToolTask, &specs, 2_000, true, &health, at);
        }
    }

    /// Only a streamed outcome (`ttft_ms = Some`) can set the EWMA. Non-streaming
    /// outcomes leave it exactly as it was, whatever their success.
    #[test]
    fn non_streaming_never_populates_ewma(
        steps in prop::collection::vec(
            (any::<bool>(), prop::option::of(0u64..60_000), any::<bool>()),
            1..40,
        ),
    ) {
        let now = Instant::now();
        let mut health = ProviderHealth::default();
        for (ok, ttft, rate_limited) in steps {
            let before = health.ewma_ttft_ms;
            health.observe(ok, ttft, rate_limited, None, Duration::from_secs(1), now);
            if ttft.is_none() {
                prop_assert_eq!(health.ewma_ttft_ms, before);
            }
        }
    }

    /// A provider that only ever answers without streaming has no TTFT, and
    /// the gate reports no estimate for it.
    #[test]
    fn all_non_streaming_provider_has_no_ttft_estimate(
        outcomes in prop::collection::vec(any::<bool>(), 1..20),
    ) {
        let gate = RouteGate::default();
        let now = Instant::now();
        let mut health = ProviderStateBook::default();
        for ok in outcomes {
            health.get_mut("quiet").observe(ok, None, false, None, gate.rate_limit_cooldown, now);
        }
        prop_assert!(health.get("quiet").is_some_and(|s| s.ewma_ttft_ms.is_none()));
        let specs = [spec("quiet", BillingClass::FreeTier, true)];
        let order = gate.select(RouteLane::FastChat, &specs, 100, false, &health, now);
        for candidate in order {
            prop_assert!(candidate.est_ttft_ms.is_none());
        }
    }

    /// On the fast lane, billing band comes first: FreeTier, then
    /// Subscription/Local, then Metered. Inside a band, lower measured TTFT
    /// comes first, and unmeasured providers are explored first.
    #[test]
    fn fast_chat_billing_bands_then_latency(
        entries in prop::collection::vec(
            (billing(), prop::option::of(0u64..=29_000)),
            1..8,
        ),
    ) {
        let gate = RouteGate::default();
        let now = Instant::now();
        let specs: Vec<ProviderSpec> = entries
            .iter()
            .enumerate()
            .map(|(i, (b, _))| spec(IDS[i], *b, true))
            .collect();
        let mut health = ProviderStateBook::default();
        for (i, (_, ttft)) in entries.iter().enumerate() {
            if let Some(ttft) = ttft {
                health
                    .get_mut(IDS[i])
                    .observe(true, Some(*ttft), false, None, gate.rate_limit_cooldown, now);
            }
        }
        let order = gate.select(RouteLane::FastChat, &specs, 2_000, false, &health, now);
        prop_assert_eq!(order.len(), specs.len());

        let keys: Vec<(usize, u64)> = order
            .iter()
            .map(|c| (band(c.spec.billing), c.est_ttft_ms.unwrap_or(0)))
            .collect();
        for pair in keys.windows(2) {
            prop_assert!(pair[0].0 <= pair[1].0, "billing band out of order: {keys:?}");
            if pair[0].0 == pair[1].0 {
                prop_assert!(pair[0].1 <= pair[1].1, "latency out of order: {keys:?}");
            }
        }
        // Metered only leads when nothing unmetered can serve the turn.
        if order.iter().any(|c| c.spec.billing != BillingClass::Metered) {
            prop_assert_ne!(order.first().map(|c| c.spec.billing), Some(BillingClass::Metered));
        }
    }

    /// Counters saturate at `u32::MAX` instead of wrapping or panicking.
    #[test]
    fn counters_saturate(
        requests in near_max_u32(),
        failures in near_max_u32(),
        consecutive in near_max_u32(),
        ok in any::<bool>(),
    ) {
        let mut health = ProviderHealth {
            window_requests: requests,
            window_failures: failures,
            consecutive_failures: consecutive,
            ..ProviderHealth::default()
        };
        health.observe(ok, None, false, None, Duration::ZERO, Instant::now());
        prop_assert_eq!(health.window_requests, requests.saturating_add(1));
        if ok {
            prop_assert_eq!(health.consecutive_failures, 0);
            prop_assert_eq!(health.window_failures, failures);
        } else {
            prop_assert_eq!(health.window_failures, failures.saturating_add(1));
            prop_assert_eq!(health.consecutive_failures, consecutive.saturating_add(1));
        }
        prop_assert!(health.failure_rate().is_none_or(f64::is_finite));
    }

    /// A non-finite EWMA is never "fast": it is benched on the fast lane and
    /// sorts behind a finite sibling on the tool lane, and it reports no TTFT
    /// estimate.
    #[test]
    fn non_finite_ewma_cannot_bypass_the_bench(
        bad in bad_ewma(),
        good in 0u64..=29_000,
    ) {
        let gate = RouteGate::default();
        let now = Instant::now();
        let mut health = ProviderStateBook::default();
        health
            .get_mut("bad")
            .observe(true, None, false, None, gate.rate_limit_cooldown, now);
        health.get_mut("bad").ewma_ttft_ms = Some(bad);
        health
            .get_mut("good")
            .observe(true, Some(good), false, None, gate.rate_limit_cooldown, now);
        let specs = [
            spec("bad", BillingClass::Subscription, true),
            spec("good", BillingClass::Subscription, true),
        ];

        let fast = gate.select(RouteLane::FastChat, &specs, 100, false, &health, now);
        prop_assert!(fast.iter().all(|c| c.spec.id != "bad"));

        let tool = gate.select(RouteLane::ToolTask, &specs, 100, false, &health, now);
        prop_assert_eq!(tool.len(), 2);
        prop_assert_eq!(tool[0].spec.id, "good");
        prop_assert!(tool[1].est_ttft_ms.is_none());
    }

    /// A fresh sample after a non-finite EWMA restarts the average from that
    /// sample. NaN is not carried forward.
    #[test]
    fn non_finite_prior_ewma_restarts_from_the_sample(
        bad in bad_ewma(),
        sample in 0u64..60_000,
    ) {
        let now = Instant::now();
        let mut health = ProviderHealth {
            ewma_ttft_ms: Some(bad),
            ..ProviderHealth::default()
        };
        health.observe(true, Some(sample), false, None, Duration::ZERO, now);
        prop_assert_eq!(health.ewma_ttft_ms, Some(sample as f64));
    }
}

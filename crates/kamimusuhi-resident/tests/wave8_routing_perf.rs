//! Wave 8: L1 model routing and L3 provider-capacity routing.
//!
//! Everything here is observable through the public resident API: the
//! account-capacity wrappers on `Shared`, `router::plan`/`route`, the probe
//! entry point and the spool. Timings print with `-- --nocapture`.

use std::path::Path;
use std::time::{Duration, Instant};

use kamimusuhi_resident::config::Config;
use kamimusuhi_resident::router::{RouteRequest, plan, prompt_tokens_est, route};
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use kamimusuhi_testkit::http_fixture::{FixtureResponse, FixtureServer};
use serde_json::{Value, json};

fn build_shared(dir: &Path, config: Value) -> Shared {
    let config: Config = serde_json::from_value(config).expect("config");
    config.validate().expect("valid config");
    let spool = Spool::new(dir.join("spool"), "pi").expect("spool");
    Shared::new(config, spool, 1, None)
}

fn base_config(dir: &Path, tiers: Value, routing: Value) -> Value {
    json!({
        "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
        "paths": {"root": dir},
        "tiers": tiers,
        "routing": routing,
    })
}

fn request(body: Value) -> RouteRequest {
    RouteRequest {
        body,
        local_only: false,
    }
}

fn plan_names(shared: &Shared, body: Value) -> Vec<String> {
    plan(shared, &request(body))
        .expect("plan")
        .into_iter()
        .map(|(tier, _)| tier.name.clone())
        .collect()
}

fn read_jsonl(dir: &Path, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            read_jsonl(&path, out);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            let text = std::fs::read_to_string(&path).expect("ledger");
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                out.push(serde_json::from_str(line).expect("ledger record"));
            }
        }
    }
}

fn ledger_records(shared: &Shared) -> Vec<Value> {
    let mut records = Vec::new();
    read_jsonl(
        &shared.spool.root().join("logs").join("routing_ledger"),
        &mut records,
    );
    records
}

fn fast_chat() -> Value {
    json!({"model": "kamimusuhi",
           "kamimusuhi_private": false,
           "messages": [{"role": "user", "content": "hi"}]})
}

fn healthy(shared: &Shared, names: &[&str]) {
    for name in names {
        shared.set_tier(name, Ok(Value::Null), 1);
    }
}

fn three_tiers() -> Value {
    json!([
        {"name": "hai", "billing": "subscription", "base_url": "https://example.invalid/v1",
         "model": "q", "privacy_ok_for_private_memory": true, "zdr_ok": true},
        {"name": "local", "billing": "local", "base_url": "http://127.0.0.1:9/v1",
         "model": "tiny", "node_local": true, "privacy_ok_for_private_memory": true},
        {"name": "llm_master", "billing": "local", "base_url": "http://127.0.0.1:9/v1",
         "model": "big", "privacy_ok_for_private_memory": true}
    ])
}

#[test]
fn provider_capacity_peek_and_admit_throughput_and_persistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let config = base_config(
        dir.path(),
        json!([]),
        json!({"provider_capacity": {"perf": {
            "max_concurrent": 4,
            "prepaid_expires_at": now + 3_600,
            "windows": [{"seconds": 3_600, "max_requests": 1_000,
                         "max_tokens": 10_000_000, "max_cost_usd": 100.0}]
        }}}),
    );
    let shared = build_shared(dir.path(), config.clone());

    // Hydrate once, then measure the steady-state hot path.
    let _ = shared.capacity_peek("perf");
    let peek = shared.capacity_peek("perf");
    assert_eq!(peek.max_concurrent, Some(4));
    assert!(!peek.window_exhausted);
    assert_eq!(peek.min_headroom_ratio, 1.0);
    assert!(peek.prepaid_urgency > 0.9, "expires within the hour");

    const PEEKS: usize = 10_000;
    let started = Instant::now();
    for _ in 0..PEEKS {
        std::hint::black_box(shared.capacity_peek("perf"));
    }
    let peek_ns = started.elapsed().as_nanos() / PEEKS as u128;

    const ADMITS: usize = 1_000;
    let started = Instant::now();
    for _ in 0..ADMITS {
        assert_eq!(shared.capacity_admit("perf"), None);
    }
    let admit_ns = started.elapsed().as_nanos() / ADMITS as u128;
    shared.capacity_record_usage("perf", 900_000, 0.001);
    let charged = shared.capacity_peek("perf");
    assert!(charged.min_headroom_ratio < 1.0, "tokens charged");

    println!(
        "provider_capacity: peek {:.3} µs/op ({PEEKS} ops), admit {:.3} µs/op ({ADMITS} ops)",
        peek_ns as f64 / 1_000.0,
        admit_ns as f64 / 1_000.0
    );
    assert!(peek_ns < 1_000_000, "peek must stay sub-millisecond");

    // 1,000 admitted requests exhaust the window; the SQLite ledger carries
    // that fact across a process-like reopen (new Shared on the same paths).
    let exhausted = shared.capacity_peek("perf");
    assert!(exhausted.window_exhausted);
    assert_eq!(exhausted.min_headroom_ratio, 0.0);
    drop(shared);
    let reopened = build_shared(dir.path(), config);
    let persisted = reopened.capacity_peek("perf");
    assert!(persisted.window_exhausted, "window survives reopen");
    assert_eq!(
        reopened.capacity_admit("perf"),
        Some("capacity_window_exhausted")
    );
}

#[test]
fn busy_tier_is_demoted_behind_idle_peers_without_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = base_config(
        dir.path(),
        three_tiers(),
        json!({"provider_capacity": {"hai": {"max_concurrent": 1}}}),
    );
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai", "local", "llm_master"]);

    assert_eq!(
        plan_names(&shared, fast_chat()),
        ["hai", "local", "llm_master"],
        "idle HAI leads in config order"
    );

    let started = Instant::now();
    let demoted = shared.with_capacity_hold("hai", || plan_names(&shared, fast_chat()));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "no blocking"
    );
    assert_eq!(
        demoted,
        ["local", "llm_master", "hai"],
        "busy HAI stays as the queued fallback"
    );
}

#[test]
fn cooling_tiers_are_skipped_before_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = base_config(
        dir.path(),
        three_tiers(),
        json!({"provider_capacity": {"hai": {"max_concurrent": 1}}}),
    );
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai", "local", "llm_master"]);
    shared.capacity_cool_down("hai", Duration::from_secs(60));

    let routed = route(&shared, &request(fast_chat()));
    assert_eq!(routed.status, 503, "only the unreachable locals remain");
    let event = routed.event.expect("event");
    assert!(
        event
            .skipped
            .iter()
            .any(|skip| skip.tier == "hai" && skip.reason == "capacity_cooldown"),
        "cooling-down HAI is skipped explicitly: {:?}",
        event.skipped
    );
    assert!(
        event
            .attempts
            .iter()
            .all(|attempt| !attempt.starts_with("hai:")),
        "no dispatch attempt on a cooling tier: {:?}",
        event.attempts
    );
}

#[test]
fn exhausted_window_is_skipped_before_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = base_config(
        dir.path(),
        three_tiers(),
        json!({"provider_capacity": {"hai": {
            "max_concurrent": 1,
            "windows": [{"seconds": 3_600, "max_requests": 1}]
        }}}),
    );
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai", "local", "llm_master"]);
    assert_eq!(shared.capacity_admit("hai"), None, "window starts empty");

    let routed = route(&shared, &request(fast_chat()));
    let event = routed.event.expect("event");
    assert!(
        event
            .skipped
            .iter()
            .any(|skip| { skip.tier == "hai" && skip.reason == "capacity_window_exhausted" }),
        "exhausted HAI is skipped explicitly: {:?}",
        event.skipped
    );
    assert!(
        event
            .attempts
            .iter()
            .all(|attempt| !attempt.starts_with("hai:")),
        "no dispatch attempt on an exhausted tier: {:?}",
        event.attempts
    );
}

#[test]
fn zdr_required_pins_hai_and_never_leaks_to_non_zdr() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tiers = three_tiers();
    // Make the local peers explicitly untrusted so only HAI qualifies.
    for tier in tiers.as_array_mut().expect("tiers") {
        if tier["name"] != "hai" {
            tier["privacy_ok_for_private_memory"] = json!(false);
            tier["zdr_ok"] = json!(false);
        }
    }
    let config = base_config(
        dir.path(),
        tiers,
        // Exercise retention independently of the default privacy floor.
        json!({"private_by_default": false, "capacity_wait_ms": 0,
               "provider_capacity": {"hai": {"max_concurrent": 1}}}),
    );
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai", "local", "llm_master"]);

    let body = json!({"model": "kamimusuhi",
                      "kamimusuhi_private": false,
                      "kamimusuhi_zdr_required": true,
                      "messages": [{"role": "user", "content": "hi"}]});
    assert_eq!(
        plan_names(&shared, body.clone()),
        ["hai"],
        "non-ZDR peers are hard-filtered"
    );

    // While HAI is busy the turn waits (bounded) instead of spilling.
    let routed = shared.with_capacity_hold("hai", || route(&shared, &request(body.clone())));
    assert_eq!(routed.status, 503);
    assert!(
        routed
            .attempts
            .iter()
            .all(|attempt| !attempt.starts_with("local:") && !attempt.starts_with("llm_master:")),
        "no non-ZDR spill: {:?}",
        routed.attempts
    );
    let event = routed.event.expect("event");
    assert!(
        event
            .skipped
            .iter()
            .any(|skip| skip.reason == "zdr_required"),
        "non-ZDR peers carry the zdr_required reason: {:?}",
        event.skipped
    );
}

#[test]
fn prompt_tokens_est_is_zero_alloc_equivalent_and_faster() {
    let body = json!({
        "model": "kamimusuhi",
        "messages": [
            {"role": "system", "content": "persona ".repeat(2_000)},
            {"role": "user", "content": "x".repeat(100_000)}
        ],
        "tools": [{"type": "function", "function": {"name": "search", "parameters": {"type": "object"}}}]
    });
    let expected = (serde_json::to_string(&body).expect("json").len() as u64).div_ceil(3);
    assert_eq!(prompt_tokens_est(&body), expected, "same byte count");
    for sample in [
        json!({"text": "line\nquote\"backslash\\tab\tctrl\u{1}unicode 日本語 /"}),
        json!([1, 2.5, true, null, -9_000_000_000_i64, 1.25e20]),
        json!({"nested": {"empty": "", "list": [{"k": "v"}]}}),
    ] {
        let expected = (serde_json::to_string(&sample).expect("json").len() as u64).div_ceil(3);
        assert_eq!(prompt_tokens_est(&sample), expected, "sample {sample}");
    }

    // Warm both paths, then compare on the same 100KB+ body.
    for _ in 0..10 {
        std::hint::black_box(prompt_tokens_est(&body));
        std::hint::black_box(body.to_string().len());
    }
    const RUNS: usize = 400;
    let started = Instant::now();
    for _ in 0..RUNS {
        std::hint::black_box(prompt_tokens_est(&body));
    }
    let fast = started.elapsed();
    let started = Instant::now();
    for _ in 0..RUNS {
        std::hint::black_box(body.to_string().len());
    }
    let old = started.elapsed();
    let speedup = old.as_secs_f64() / fast.as_secs_f64().max(f64::MIN_POSITIVE);
    println!(
        "prompt_tokens_est: {} bytes, fast {:.3} ms/op, stringify {:.3} ms/op, {speedup:.2}x",
        expected * 3,
        fast.as_secs_f64() * 1_000.0 / RUNS as f64,
        old.as_secs_f64() * 1_000.0 / RUNS as f64,
    );
    assert!(fast < old, "byte counter must beat materializing a String");
}

#[test]
fn routing_ledger_records_structured_rows() {
    let completion = json!({
        "model": "fixture-model",
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3, "cost_usd": 0.0002}
    })
    .to_string();
    let server = FixtureServer::always(FixtureResponse::RawHttp {
        response: format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{completion}",
            completion.len()
        ),
    })
    .expect("fixture");

    let dir = tempfile::tempdir().expect("tempdir");
    let config = base_config(
        dir.path(),
        json!([
            {"name": "hai", "billing": "subscription", "base_url": server.base_url(),
             "model": "q", "privacy_ok_for_private_memory": true, "zdr_ok": true},
            {"name": "free", "billing": "free_tier", "base_url": "http://127.0.0.1:9/v1",
             "model": "f", "privacy_ok_for_private_memory": false, "zdr_ok": false}
        ]),
        json!({"private_by_default": false, "provider_capacity": {"hai": {
            "max_concurrent": 1,
            "windows": [{"seconds": 3_600, "max_requests": 100,
                         "max_tokens": 10_000, "max_cost_usd": 1.0}]
        }}}),
    );
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai", "free"]);

    let routed = route(
        &shared,
        &request(json!({
            "model": "kamimusuhi",
            "kamimusuhi_private": false,
            "kamimusuhi_zdr_required": true,
            "kamimusuhi_complexity": 2,
            "kamimusuhi_task_kind": "coding",
            "kamimusuhi_task_id": "task-42",
            "kamimusuhi_parent_id": "task-41",
            "messages": [{"role": "user", "content": "hi"}]
        })),
    );
    assert_eq!(routed.status, 200);
    assert!(shared.capacity_peek("hai").min_headroom_ratio < 1.0);

    let records = ledger_records(&shared);
    let record = records
        .iter()
        .find(|record| record["task_id"] == "task-42")
        .expect("ledger row");
    assert_eq!(record["parent_id"], "task-41");
    assert_eq!(record["signals"]["lane"], "DEEP_REASONING");
    assert_eq!(record["signals"]["complexity"], 2);
    assert_eq!(record["signals"]["private"], false);
    assert_eq!(record["signals"]["zdr_required"], true);
    assert_eq!(record["signals"]["tool_required"], false);
    assert_eq!(record["signals"]["task_kind"], "coding");
    assert_eq!(record["decision"]["tier"], "hai");
    assert_eq!(record["decision"]["model"], "fixture-model");
    assert!(
        record["decision"]["skipped"]
            .as_array()
            .expect("skipped")
            .iter()
            .any(|skip| skip["tier"] == "free" && skip["reason"] == "zdr_required"),
        "skipped candidates are recorded: {}",
        record["decision"]["skipped"]
    );
    assert_eq!(record["capacity_snapshot"]["peek"]["max_concurrent"], 1);
    assert_eq!(
        record["capacity_snapshot"]["admission"]["in_flight"], 1,
        "admission snapshot is present"
    );
    assert_eq!(record["outcome"]["ok"], true);
    assert_eq!(record["outcome"]["prompt_tokens"], 12);
    assert_eq!(record["outcome"]["completion_tokens"], 3);
    assert_eq!(record["outcome"]["cost_usd"], 0.0002);
    assert_eq!(record["escalation_count"], 0);
}

#[test]
fn missing_configured_model_marks_the_tier_unhealthy() {
    let catalog = json!({"data": [{"id": "other-model"}, {"id": "another"}]}).to_string();
    let server = FixtureServer::always(FixtureResponse::RawHttp {
        response: format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{catalog}",
            catalog.len()
        ),
    })
    .expect("fixture");

    let dir = tempfile::tempdir().expect("tempdir");
    let tier = json!({"name": "hai", "billing": "subscription",
                      "base_url": server.base_url(), "model": "configured-model",
                      "privacy_ok_for_private_memory": true});
    let config = base_config(dir.path(), json!([tier.clone()]), json!({}));
    let shared = build_shared(dir.path(), config);
    let parsed = shared.config.tiers[0].clone();

    let outcome = kamimusuhi_resident::probes::probe_tier(&parsed);
    assert_eq!(
        outcome.as_ref().expect("catalog")["configured_model_listed"],
        false
    );
    shared.set_tier_probe("hai", outcome, 1);

    assert!(!shared.tier_healthy("hai"), "configured miss is unhealthy");
    let tiers = shared.tiers.read().expect("tiers");
    assert_eq!(tiers["hai"].detail["configured_model_listed"], false);
    assert!(
        tiers["hai"]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("configured model not listed in /models")),
        "explicit error: {:?}",
        tiers["hai"].error
    );
    drop(tiers);
    let health = shared.health();
    assert_eq!(health["tiers"]["hai"], false);
}

#[test]
fn completion_latency_stats_feed_router_tie_breakers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tiers = three_tiers();
    tiers.as_array_mut().expect("tiers").truncate(2);
    let completion = json!({
        "model": "q",
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
    })
    .to_string();
    let server = FixtureServer::always(FixtureResponse::RawHttp {
        response: format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{completion}",
            completion.len()
        ),
    })
    .expect("fixture");
    tiers[0]["base_url"] = json!(server.base_url());
    let config = base_config(dir.path(), tiers, json!({}));
    let shared = build_shared(dir.path(), config);
    healthy(&shared, &["hai"]);

    let routed = route(
        &shared,
        &request(json!({"model": "kamimusuhi",
                        "messages": [{"role": "user", "content": "hi"}]})),
    );
    assert_eq!(routed.status, 200);
    let tiers = shared.tiers.read().expect("tiers");
    let tier = &tiers["hai"];
    assert_eq!(tier.completed_ok, 1);
    assert_eq!(tier.completion_samples(), 1);
    assert!(tier.latency_p50_ms() > 0 || tier.completion_ewma().is_some());
    assert_eq!(
        tier.latency_p90_ms(),
        tier.latency_p50_ms(),
        "one sample has identical percentiles"
    );
}

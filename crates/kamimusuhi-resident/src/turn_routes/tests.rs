use super::*;
use crate::router::{RouteRequest, plan};
use crate::spool::Spool;
use kamimusuhi_runtime::route_gate::{LaneRecord, RouteGate, RouteLane};
use std::time::Instant;

fn shared() -> (Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({
        "node":{"id":"fixture","role":"continuity","listen":"127.0.0.1:0"},
        "paths":{"root":dir.path()},
        "tiers":[
            {"name":"a","billing":"local","model":"a-1","base_url":"http://127.0.0.1:9/v1", "privacy_ok_for_private_memory":true},
            {"name":"b","billing":"local","model":"b-1","base_url":"http://127.0.0.1:9/v1", "privacy_ok_for_private_memory":true},
        ]
    })).unwrap();
    let spool = Spool::new(dir.path().join("spool"), "fixture").unwrap();
    (Shared::new(config, spool, 1, None), dir)
}

fn event(s: &Shared, tier: &str) -> RouteEvent {
    let lane = RouteLane::FastChat;
    let book = s.route_health.lock().unwrap();
    let candidate = RouteGate::default()
        .select(lane, &s.config.tiers, 4, true, &book, Instant::now())
        .into_iter()
        .find(|c| c.spec.name == tier)
        .unwrap();
    RouteEvent {
        ok: true,
        tier: Some(tier.into()),
        model: Some(candidate.spec.model.clone()),
        lane: Some("FAST_CHAT".into()),
        grounds: Some(candidate.grounds),
        ..Default::default()
    }
}

fn record(s: &Shared, tier: &str) -> LaneRecord {
    s.route_health
        .lock()
        .unwrap()
        .get(tier)
        .map(|h| h.lane_record(RouteLane::FastChat))
        .unwrap_or_default()
}

fn grade(key: &str, content: &str, passed: Option<bool>, selected: bool) -> Value {
    json!({"key":key,"digest":content_digest(content.as_bytes()),"accepted":passed,"selected":selected})
}

fn response(content: &str) -> Value {
    json!({"choices":[{"message":{"content":content}}]})
}

#[test]
fn judge_tool_calls_and_parallel_identical_text_do_not_receive_the_grade() {
    let (s, _dir) = shared();
    let mut turn = TurnRoutes::default();
    let body = response("private answer");
    turn.push(event(&s, "a"), Some("decision"), &body);
    turn.push(
        event(&s, "a"),
        Some("generation:winner"),
        &json!({"choices":[{"message":{"content":"private answer","tool_calls":[{}]}}]}),
    );
    turn.push(event(&s, "a"), Some("generation:other"), &body);
    turn.push(event(&s, "b"), Some("generation:winner"), &body);
    turn.push(event(&s, "a"), Some("evaluation"), &body);
    let (route, routes, truncated) = turn.finish(
        &s,
        &json!({"response":"private answer",
        "route_assessments":[grade("winner","private answer",Some(true),true)]}),
    );
    assert!(!truncated);
    assert_eq!(route["tier"], "b");
    assert_eq!(routes.len(), 5);
    assert_eq!(routes[3]["quality_bps"], 10_000);
    assert_eq!(
        routes
            .iter()
            .filter(|r| !r["quality_bps"].is_null())
            .count(),
        1
    );
    let serialized = serde_json::to_string(&routes).unwrap();
    assert!(
        !serialized.contains("private answer")
            && !serialized.contains("winner")
            && !serialized.contains("sha256:")
    );
    assert_eq!(record(&s, "a").quality_samples, 0);
    assert_eq!(record(&s, "b").quality_samples, 1);
    assert_eq!(
        record(&s, "b").samples,
        0,
        "a delayed grade cannot double count transport"
    );
}

#[test]
fn unjudged_ambiguous_changed_failed_or_truncated_calls_stay_ungraded() {
    let (s, _dir) = shared();
    for case in [
        "ungraded",
        "duplicate",
        "altered",
        "error",
        "truncated",
        "unknown",
        "forced",
        "different_model",
        "unknown_key",
        "duplicate_grade",
        "different_digest",
    ] {
        let mut turn = TurnRoutes::default();
        let mut ev = event(&s, "a");
        if case == "error" {
            ev.ok = false;
        }
        if case == "forced" {
            ev.grounds.as_mut().unwrap().lane = None;
        }
        if case == "different_model" {
            ev.model = Some("other".into());
        }
        let stage = (case != "unknown").then_some("generation:c1");
        let body = response("answer");
        turn.push(ev, stage, &body);
        if case == "duplicate" {
            turn.push(event(&s, "b"), stage, &body);
        }
        if case == "truncated" {
            for _ in 0..64 {
                turn.push(event(&s, "b"), Some("decision"), &body);
            }
        }
        let key = if case == "unknown_key" { "other" } else { "c1" };
        let judged = if case == "different_digest" {
            "changed"
        } else {
            "answer"
        };
        let mut grades = vec![grade(
            key,
            judged,
            (case != "ungraded").then_some(true),
            true,
        )];
        if case == "duplicate_grade" {
            grades.push(grade(key, judged, Some(false), false));
        }
        let content = if case == "altered" { "changed" } else { judged };
        let (_, routes, truncated) =
            turn.finish(&s, &json!({"response":content,"route_assessments":grades}));
        assert_eq!(truncated, case == "truncated");
        assert!(routes.len() <= 64);
        assert_eq!(record(&s, "a").quality_samples, 0, "{case}");
        assert_eq!(record(&s, "b").quality_samples, 0, "{case}");
    }
}

#[test]
fn refusal_and_repair_have_distinct_grades_even_with_identical_text() {
    let (s, _dir) = shared();
    let mut turn = TurnRoutes::default();
    turn.push(
        event(&s, "a"),
        Some("generation:first"),
        &response("answer"),
    );
    turn.push(
        event(&s, "b"),
        Some("generation:repair"),
        &response("answer"),
    );
    let (primary,_,_)=turn.finish(&s,&json!({"response":"answer",
       "route_assessments":[grade("first","answer",Some(false),false),grade("repair","answer",Some(true),true)]}));
    assert_eq!(primary["tier"], "b");
    assert_eq!(record(&s, "a").quality_bps(), Some(0));
    assert_eq!(record(&s, "b").quality_bps(), Some(10_000));
    let mut turn = TurnRoutes::default();
    turn.push(
        event(&s, "b"),
        Some("generation:refused"),
        &response("unsafe"),
    );
    let (primary,routes,_)=turn.finish(&s,&json!({"error":"GATE_REFUSED","route_assessments":[grade("refused","unsafe",Some(false),false)]}));
    assert_eq!(record(&s, "b").quality_bps(), Some(5_000));
    assert!(primary.is_null());
    assert_eq!(routes[0]["quality_bps"], 0);
}

#[test]
fn only_mature_grades_change_order_and_never_override_hard_filters() {
    let (mut s, _dir) = shared();
    let first = |s: &Shared, model: &str, lane: &str| {
        let request = RouteRequest {
            body: json!({"model":model,"messages":[{"role":"user","content":"hello"}],"kamimusuhi_route_lane":lane,"kamimusuhi_private":true}),
            local_only: false,
        };
        plan(s, &request).unwrap()[0].0.name.clone()
    };
    for i in 0..4 {
        assert_eq!(first(&s, "auto", "FAST_CHAT"), "a", "{i}");
        let mut turn = TurnRoutes::default();
        turn.push(event(&s, "a"), Some("generation:first"), &response("wrong"));
        turn.push(
            event(&s, "b"),
            Some("generation:repair"),
            &response("right"),
        );
        turn.finish(&s,&json!({"response":"right","route_assessments":[grade("first","wrong",Some(false),false),grade("repair","right",Some(true),true)]}));
    }
    assert_eq!(first(&s, "auto", "FAST_CHAT"), "b");
    assert_eq!(first(&s, "auto", "DEEP_REASONING"), "a");
    assert_eq!(first(&s, "a", "FAST_CHAT"), "a");
    s.config.tiers[0].prefer_lanes = vec![RouteLane::FastChat];
    assert_eq!(first(&s, "auto", "FAST_CHAT"), "a");
    s.config.tiers[0].prefer_lanes.clear();
    s.config.tiers[1].privacy_ok_for_private_memory = Some(false);
    assert_eq!(first(&s, "auto", "FAST_CHAT"), "a");
    s.config.tiers[1].privacy_ok_for_private_memory = Some(true);
    s.config.tiers[1].billing = Some(crate::config::TierBilling::Metered);
    assert_eq!(first(&s, "auto", "FAST_CHAT"), "a");
    s.config.tiers[1].billing = Some(crate::config::TierBilling::Local);
    let status = s.status();
    assert_eq!(
        status["routing"]["completions"]["b"]["generation_quality"]["FAST_CHAT"]["quality_samples"],
        4
    );
    s.config.tiers[1].capacity_group = Some("hai".into());
    s.with_capacity_hold("hai", || {
        assert_eq!(first(&s, "auto", "FAST_CHAT"), "a");
    });
    s.config.tiers[1].capacity_group = None;
    s.route_health.lock().unwrap().get_mut("b").observe(
        false,
        None,
        false,
        None,
        std::time::Duration::ZERO,
        Instant::now(),
    );
    assert_eq!(first(&s, "auto", "FAST_CHAT"), "a");
}

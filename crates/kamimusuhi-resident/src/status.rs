//! `kamimusuhi status`: one screen covering Pi / llm_master / NAS / HAI.

use std::fmt::Write as _;
use std::time::Duration;

use kamimusuhi_core::interoception::{InteroceptionSnapshot, ViabilityRegulator};
use kamimusuhi_resource_http::Header;
use serde_json::{Value, json};

use crate::probes::get_json;

/// Key of the derived interoception block in a `/status` document.
pub const INTEROCEPTION_KEY: &str = "interoception";

/// Reference spool sizes used to normalize backlog pressure when the node has
/// not flagged the backlog yet. They describe "large", not a configured
/// threshold: an operator warning or an unavailable NAS is harder evidence and
/// takes precedence.
const SPOOL_FILES_REFERENCE: f64 = 500.0;
const SPOOL_BYTES_REFERENCE: f64 = 512.0 * 1024.0 * 1024.0;

pub fn fetch(url: &str, token: Option<&str>) -> Result<Value, String> {
    let headers: Vec<Header> = token
        .map(|t| Header {
            name: "Authorization".to_owned(),
            value: format!("Bearer {t}"),
        })
        .into_iter()
        .collect();
    let mut status = get_json(url, "/status", &headers, Duration::from_secs(8))?;
    // The payload is enriched at the boundary, never rewritten: every field the
    // node reported is kept exactly as it was.
    attach_interoception(&mut status);
    Ok(status)
}

fn mark(ok: bool) -> &'static str {
    if ok { "OK  " } else { "DOWN" }
}

fn s(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "-".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn clamp_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Healthy share of probe records that actually report health. Entries with
/// no `healthy` field are unmeasured and must not be counted as failures.
fn measured_health_ratio(entries: Option<&serde_json::Map<String, Value>>) -> Option<f64> {
    let entries = entries?;
    let mut measured = 0usize;
    let mut healthy = 0usize;
    for entry in entries.values() {
        if let Some(ok) = entry.get("healthy").and_then(Value::as_bool) {
            measured += 1;
            if ok {
                healthy += 1;
            }
        }
    }
    (measured > 0).then(|| healthy as f64 / measured as f64)
}

/// Share of failed completions in the router's observation window.
fn completion_failure_ratio(routing: &Value) -> Option<f64> {
    let completions = routing.get("completions")?.as_object()?;
    let mut observations = 0u64;
    let mut failures = 0u64;
    for entry in completions.values() {
        observations += entry
            .get("observations")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        failures += entry.get("failures").and_then(Value::as_u64).unwrap_or(0);
    }
    (observations > 0).then(|| clamp_unit(failures as f64 / observations as f64))
}

fn peer_connectivity(status: &Value) -> f64 {
    measured_health_ratio(status.get("peers").and_then(Value::as_object)).unwrap_or(1.0)
}

fn nas_connectivity(status: &Value) -> f64 {
    let nas = &status["nas"];
    if !nas
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return 1.0;
    }
    if nas
        .get("probe")
        .and_then(|probe| probe.get("healthy"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        1.0
    } else {
        0.0
    }
}

fn memory_integrity_signal(status: &Value) -> f64 {
    let mut integrity: f64 = match status["memory_stall"].get("state").and_then(Value::as_str) {
        // Memory that cannot grow while conversation accumulates is the
        // strongest integrity failure the resident can observe.
        Some("stalled") => 0.05,
        Some("ok") | Some("disabled") | None => 1.0,
        // A check that could not run is unknown, not healthy.
        Some(_) => 0.5,
    };
    if status["routing"]["usage"]["persistence_healthy"].as_bool() == Some(false) {
        integrity = integrity.min(0.5);
    }
    integrity
}

fn consolidation_debt_signal(status: &Value) -> f64 {
    let nas = &status["nas"];
    if status["memory_stall"]["state"].as_str() == Some("stalled") {
        return 0.9;
    }
    let nas_configured = nas
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let nas_unavailable = nas_configured && nas_connectivity(status) < 1.0;
    let backlog_warned = nas
        .get("spool_warn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if nas_unavailable || backlog_warned {
        return 0.9;
    }
    let files = nas
        .get("spool_backlog_files")
        .and_then(Value::as_u64)
        .unwrap_or(0) as f64;
    let bytes = nas
        .get("spool_backlog_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0) as f64;
    (files / SPOOL_FILES_REFERENCE)
        .max(bytes / SPOOL_BYTES_REFERENCE)
        .clamp(0.0, 0.7)
}

fn budget_headroom_signal(status: &Value) -> f64 {
    let guard = &status["routing"]["cost_guard"];
    let mut headroom = 1.0;
    let spent = guard.get("session_usd").and_then(Value::as_f64);
    let remaining = guard.get("session_remaining_usd").and_then(Value::as_f64);
    if let (Some(spent), Some(remaining)) = (spent, remaining) {
        let spent = spent.max(0.0);
        let remaining = remaining.max(0.0);
        let total = spent + remaining;
        if total.is_finite() && total > 0.0 {
            headroom = clamp_unit(remaining / total);
        }
    }
    if status["hai_account"]["detail"]["low_balance"].as_bool() == Some(true) {
        headroom = headroom.min(0.1);
    }
    headroom
}

/// Derive the viability snapshot from the operational evidence the resident
/// already publishes. Only owned telemetry feeds the snapshot: tier and
/// completion health, peer and NAS reachability, spool backlog, memory stall
/// state and the budget/usage rollup.
///
/// Missing sections mean "not configured" and stay healthy; an explicit failed
/// probe is never optimistic. Signals with no resident owner (novelty,
/// unresolved goals, privacy risk) are reported as zero rather than invented.
pub fn interoception_snapshot(status: &Value) -> InteroceptionSnapshot {
    let routing = &status["routing"];
    let tier_pressure = measured_health_ratio(routing.get("tiers").and_then(Value::as_object))
        .map(|ratio| 1.0 - ratio);
    let completion_error = completion_failure_ratio(routing);
    let compute_pressure = tier_pressure
        .unwrap_or(0.0)
        .max(completion_error.unwrap_or(0.0));
    let prediction_error = completion_error.unwrap_or(0.0);

    InteroceptionSnapshot::sanitized(
        compute_pressure,
        memory_integrity_signal(status),
        prediction_error,
        0.0,
        0.0,
        consolidation_debt_signal(status),
        budget_headroom_signal(status),
        peer_connectivity(status).min(nas_connectivity(status)),
        0.0,
    )
}

/// The `interoception` object for `/status`: a live snapshot plus the
/// regulator's read-only decision. Every emitted control signal carries its
/// reasons, and no field here can mutate canonical state.
pub fn interoception(status: &Value) -> Value {
    let snapshot = interoception_snapshot(status);
    let report = ViabilityRegulator::evaluate(&snapshot);
    json!({
        "snapshot": snapshot,
        "sleep_pressure_high": report.sleep_pressure_high,
        "degrade_to_reflex": report.degrade_to_reflex,
        "salience_threshold": report.salience_threshold,
        "maintenance_actions": report
            .maintenance_actions
            .iter()
            .map(|action| action.as_str())
            .collect::<Vec<_>>(),
        "reasons": report
            .reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

/// Add (or refresh) the derived block without touching any existing field.
/// Returns `false` when the document is not a JSON object.
pub fn attach_interoception(status: &mut Value) -> bool {
    let block = interoception(status);
    match status {
        Value::Object(map) => {
            map.insert(INTEROCEPTION_KEY.to_owned(), block);
            true
        }
        _ => false,
    }
}

/// `via tier/model` label for a route record (`kamimusuhi_route`, a talk
/// reply's `route` object, or `routing.last_route`). `None` when no route
/// was recorded.
pub fn route_target_label(route: &Value) -> Option<String> {
    let tier = route.get("tier").and_then(Value::as_str)?;
    let model = route.get("model").and_then(Value::as_str);
    Some(match model {
        Some(model) => format!("via {tier}/{model}"),
        None => format!("via {tier}"),
    })
}

/// Cost label for a route record: the dollar amount for metered turns, or
/// the plan kind for unmetered ones. `None` when the plan is undeclared —
/// an unknown cost basis is never shown as free.
pub fn route_cost_label(route: &Value) -> Option<String> {
    let billing = route.get("billing").and_then(Value::as_str);
    let cost = route.get("cost_usd").and_then(Value::as_f64);
    let estimated = route.get("cost_kind").and_then(Value::as_str) == Some("estimate");
    let amount = |c: f64| {
        if estimated {
            format!("~${c:.4}")
        } else {
            format!("${c:.4}")
        }
    };
    match billing {
        Some("metered") => Some(cost.map(amount).unwrap_or_else(|| "従量".to_owned())),
        Some("subscription") => Some("サブスク".to_owned()),
        Some("free_tier") => Some("無料枠".to_owned()),
        Some("local") => Some("local".to_owned()),
        _ => cost.map(amount),
    }
}

/// Prefix-cache label for a route record: `cached=N hit=M%` where the hit
/// rate is cached/(prompt+cached) — the same accounting as the usage
/// rollup. `None` when the provider reported no cache reads.
pub fn route_cache_label(route: &Value) -> Option<String> {
    let cached = route.get("cached_tokens").and_then(Value::as_u64)?;
    let prompt = route
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = prompt.saturating_add(cached);
    Some(if total > 0 {
        format!(
            "cached={cached} hit={:.0}%",
            100.0 * cached as f64 / total as f64
        )
    } else {
        format!("cached={cached}")
    })
}

/// Render the status document. Returns the text and whether everything
/// required for normal operation is healthy.
pub fn render(status: &Value) -> (String, bool) {
    let mut out = String::new();
    let mut all_ok = true;
    let node = &status["node"];
    let _ = writeln!(
        out,
        "Kamimusuhi status @ {}  (queried node: {} / {})",
        s(status.get("generated_at")),
        s(node.get("node")),
        s(node.get("role"))
    );
    let _ = writeln!(out);

    // Nodes: self + peers.
    let _ = writeln!(out, "NODES");
    let self_line = format!(
        "  [{}] {:<11} role={:<10} up={}s epoch={} kcore={} local_llm={}",
        mark(true),
        s(node.get("node")),
        s(node.get("role")),
        s(node.get("uptime_secs")),
        s(node.get("boot_epoch")),
        s(node.get("kcore")),
        s(node.get("local_llm")),
    );
    let _ = writeln!(out, "{self_line}");
    if status["intercom"]["enabled"] == true
        && let Some(storage) = status["intercom"]["storage"].as_str()
        && storage != "ready"
    {
        all_ok = false;
        let _ = writeln!(out, "  [{}] intercom storage={storage}", mark(false));
    }
    if let Some(peers) = status["peers"].as_object() {
        for (id, peer) in peers {
            let ok = peer["healthy"].as_bool().unwrap_or(false);
            all_ok &= ok;
            let d = &peer["detail"];
            if ok {
                let gpu = d["gpu"]
                    .as_array()
                    .map(|g| {
                        g.iter()
                            .map(|g| {
                                format!(
                                    "{}:{}/{}MiB",
                                    s(g.get("name")),
                                    s(g.get("memory_used_mib")),
                                    s(g.get("memory_total_mib"))
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_else(|| "-".to_owned());
                let _ = writeln!(
                    out,
                    "  [{}] {:<11} role={:<10} up={}s local_llm={} nas={} gpu={}",
                    mark(true),
                    id,
                    s(d.get("role")),
                    s(d.get("uptime_secs")),
                    s(d.get("local_llm")),
                    s(d.get("nas")),
                    gpu
                );
            } else {
                let _ = writeln!(
                    out,
                    "  [{}] {:<11} last_ok={} error={}",
                    mark(false),
                    id,
                    s(peer.get("last_ok")),
                    s(peer.get("error"))
                );
            }
        }
    }

    // Routing.
    let routing = &status["routing"];
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "ROUTING  order={}  active_primary={}",
        routing["order"]
            .as_array()
            .map(|o| o.iter().map(|x| s(Some(x))).collect::<Vec<_>>().join(" → "))
            .unwrap_or_default(),
        s(routing.get("active_primary"))
    );
    if let Some(tiers) = routing["tiers"].as_object() {
        for (name, tier) in tiers {
            let ok = tier["healthy"].as_bool().unwrap_or(false);
            let _ = writeln!(
                out,
                "  [{}] {:<11} latency={}ms checked={} {}",
                mark(ok),
                name,
                s(tier.get("latency_ms")),
                s(tier.get("checked_at")),
                if ok {
                    String::new()
                } else {
                    format!("error={}", s(tier.get("error")))
                }
            );
        }
    }
    if routing["active_primary"].is_null() {
        all_ok = false;
    }
    if let Some(last) = routing.get("last_route").filter(|v| !v.is_null()) {
        let cost = last
            .get("cost_usd")
            .and_then(Value::as_f64)
            .map(|c| format!(" cost=${c:.4}"))
            .unwrap_or_default();
        let cache = route_cache_label(last)
            .map(|c| format!(" {c}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  last request: tier={} model={} billing={} ok={} {}ms{}{} attempts={}",
            s(last.get("tier")),
            s(last.get("model")),
            s(last.get("billing")),
            s(last.get("ok")),
            s(last.get("latency_ms")),
            cost,
            cache,
            s(last.get("attempts"))
        );
    }

    // NAS.
    let nas = &status["nas"];
    let _ = writeln!(out);
    if nas["configured"].as_bool().unwrap_or(false) {
        let ok = nas["probe"]["healthy"].as_bool().unwrap_or(false);
        all_ok &= ok;
        let _ = writeln!(
            out,
            "NAS  [{}] {}  {}",
            mark(ok),
            s(nas.get("root")),
            if ok {
                String::new()
            } else {
                format!("error={}", s(nas["probe"].get("error")))
            }
        );
        let _ = writeln!(
            out,
            "  spool backlog: {} files / {} bytes{}   last sync ok: {}",
            s(nas.get("spool_backlog_files")),
            s(nas.get("spool_backlog_bytes")),
            if nas["spool_warn"].as_bool().unwrap_or(false) {
                " (WARN: large)"
            } else {
                ""
            },
            s(nas["sync"].get("last_success"))
        );
    } else {
        let _ = writeln!(out, "NAS  [----] not configured (spool only)");
    }

    // HAI is optional. A local-only node does not have a missing dependency.
    if let Some(hai_tier) = routing["tiers"].get("hai") {
        let _ = writeln!(out);
        let hai_ok = hai_tier["healthy"].as_bool().unwrap_or(false);
        let account = &status["hai_account"];
        let _ = writeln!(
            out,
            "HAI  [{}] api latency={}ms  balance={} JPY{}",
            mark(hai_ok),
            s(hai_tier.get("latency_ms")),
            s(account["detail"].get("balance_jpy")),
            if account["detail"]["low_balance"].as_bool().unwrap_or(false) {
                "  (LOW)"
            } else {
                ""
            }
        );
        all_ok &= hai_ok;
    }

    let kcore = &status["kcore"];
    if !kcore.is_null() {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "K-CORE  state={} restarts={} last_output={}",
            s(kcore.get("state")),
            s(kcore.get("restarts")),
            s(kcore["last_output"].get("at"))
        );
    }
    let cognition = &status["cognition"];
    if !cognition.is_null() {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "COGNITION  state={} subject={} last_run={} reason={}",
            s(cognition.get("state")),
            s(cognition.get("subject")),
            s(cognition.get("last_run")),
            s(cognition.get("reason")),
        );
        all_ok &= cognition["state"] != "failed";
    }
    // Memory stall: conversation accumulating while canonical memory does
    // not grow. A stall fails the overall status; a check that could not run
    // is shown but is not itself a stall.
    let stall = &status["memory_stall"];
    if !stall.is_null() && stall["state"] != "disabled" {
        let stalled = stall["state"] == "stalled";
        all_ok &= !stalled;
        let label = match stall["state"].as_str() {
            Some("stalled") => "WARN",
            Some("ok") => "OK  ",
            _ => "----",
        };
        let thresholds = &stall["thresholds"];
        let refused = ["reject", "quarantine"]
            .iter()
            .filter_map(|k| stall["memory_decisions"].get(*k).and_then(Value::as_u64))
            .sum::<u64>()
            + stall["reflection_drafts_rejected"].as_u64().unwrap_or(0);
        let _ = writeln!(out);
        if stall["state"] == "ok" || stalled {
            let _ = writeln!(
                out,
                "MEMORY  [{label}] state={} reason={} utterances_since_memory={}/{} quiet={}s/{}s last_memory={}",
                s(stall.get("state")),
                s(stall.get("reason")),
                s(stall.get("user_utterances_since_memory")),
                s(thresholds.get("min_user_utterances")),
                s(stall.get("quiet_secs")),
                s(thresholds.get("min_quiet_secs")),
                s(stall.get("last_memory_at")),
            );
            let _ = writeln!(
                out,
                "  since then: reflections={} memory_proposals={} refused={} ephemeral_utterances_not_counted={} checked={}",
                s(stall.get("reflections_since_memory")),
                s(stall.get("memory_proposals")),
                refused,
                s(stall.get("ephemeral_user_utterances_since_memory")),
                s(stall.get("checked_at")),
            );
        } else {
            let _ = writeln!(
                out,
                "MEMORY  [{label}] state={} reason={} last_verdict={} checked={}",
                s(stall.get("state")),
                s(stall.get("reason")),
                s(stall["last_verdict"].get("state")),
                s(stall.get("checked_at")),
            );
        }
    }
    if let Some(servers) = status["mcp"].as_array().filter(|s| !s.is_empty()) {
        let _ = writeln!(out);
        let _ = writeln!(out, "MCP");
        for server in servers {
            let running = server["state"] == "running";
            all_ok &= running;
            let _ = writeln!(
                out,
                "  [{}] {:<11} tools={} {}",
                mark(running),
                s(server.get("name")),
                s(server.get("tools")),
                if running {
                    String::new()
                } else {
                    format!("error={}", s(server.get("error")))
                }
            );
        }
    }
    if let Some(jobs) = status["jobs"].as_object().filter(|j| !j.is_empty()) {
        let _ = writeln!(out);
        let _ = writeln!(out, "JOBS");
        for (name, job) in jobs {
            let ok = job["ok"].as_bool().unwrap_or(false);
            all_ok &= ok;
            let detail = if ok {
                String::new()
            } else {
                format!(
                    "error={} {}",
                    s(job.get("error")),
                    job["stderr_tail"]
                        .as_array()
                        .and_then(|t| t.last())
                        .and_then(Value::as_str)
                        .unwrap_or("")
                )
            };
            let _ = writeln!(
                out,
                "  [{}] {:<11} last={} {}",
                mark(ok),
                name,
                s(job.get("last_run")),
                detail
            );
        }
    }
    // Node-task delegation (light/heavy split): queue depth, outcomes and
    // the few most recent records — ids and states only, never payloads.
    let delegations = &status["delegations"];
    let pending = delegations["pending"].as_u64().unwrap_or(0);
    let recent = delegations["recent"].as_array();
    if delegations["enabled"].as_bool().unwrap_or(false)
        && (pending > 0 || recent.is_some_and(|r| !r.is_empty()))
    {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "DELEGATIONS  pending={} completed={} failed={} timeouts={} retries={} last={}ms",
            pending,
            s(delegations.get("completed")),
            s(delegations.get("failed")),
            s(delegations.get("timeouts")),
            s(delegations.get("retries")),
            s(delegations.get("last_latency_ms")),
        );
        for t in recent.into_iter().flatten().take(5) {
            let terminal = ["completed", "failed", "timeout", "cancelled"]
                .contains(&t["state"].as_str().unwrap_or(""));
            let _ = writeln!(
                out,
                "  [{}] {:<14} {:<20} {} {}",
                mark(!terminal || t["state"] == "completed"),
                s(t.get("state")),
                s(t.get("task_id")),
                s(t.get("type")),
                t.get("node")
                    .map(|n| format!("→ {}", s(Some(n))))
                    .unwrap_or_default(),
            );
        }
        if let Some(e) = delegations.get("last_error").filter(|v| !v.is_null()) {
            let _ = writeln!(out, "  last_error: {}", s(Some(e)));
        }
    }

    if let Some(pending) = status["approvals_pending"]
        .as_array()
        .filter(|p| !p.is_empty())
    {
        let _ = writeln!(out);
        let _ = writeln!(out, "APPROVALS PENDING ({})", pending.len());
        for a in pending {
            let _ = writeln!(out, "  {}", describe_approval(a));
        }
    }
    // Interoception is derived evidence, not a health verdict: it is shown
    // when present (the fetch boundary attaches it) and never changes the
    // status exit code.
    let interoception = &status[INTEROCEPTION_KEY];
    if interoception.is_object() {
        let snapshot = &interoception["snapshot"];
        let degraded = interoception["sleep_pressure_high"]
            .as_bool()
            .unwrap_or(false)
            || interoception["degrade_to_reflex"]
                .as_bool()
                .unwrap_or(false);
        let list = |key: &str| {
            interoception[key]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| s(Some(item)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|line| !line.is_empty())
                .unwrap_or_else(|| "-".to_owned())
        };
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "INTEROCEPTION  [{}] sleep={} reflex={} salience={:.2}",
            mark(!degraded),
            s(interoception.get("sleep_pressure_high")),
            s(interoception.get("degrade_to_reflex")),
            interoception["salience_threshold"].as_f64().unwrap_or(0.5),
        );
        let _ = writeln!(
            out,
            "  compute={} memory={} debt={} budget={} connectivity={}",
            s(snapshot.get("compute_pressure")),
            s(snapshot.get("memory_integrity")),
            s(snapshot.get("consolidation_debt")),
            s(snapshot.get("budget_headroom")),
            s(snapshot.get("connectivity_health")),
        );
        let _ = writeln!(out, "  actions: {}", list("maintenance_actions"));
        let _ = writeln!(out, "  reasons: {}", list("reasons"));
    }
    let snapshot = &status["snapshot"];
    if !snapshot.is_null() {
        let _ = writeln!(
            out,
            "SNAPSHOT  ok={} at={} {}",
            s(snapshot.get("ok")),
            s(snapshot.get("at")),
            s(snapshot.get("error").or(snapshot.get("staged")))
        );
    }
    (out, all_ok)
}

/// One line for an approval request: id, tool and the most telling argument.
pub fn describe_approval(a: &Value) -> String {
    let args = &a["arguments"];
    let target = ["path", "file", "note", "oldPath", "url"]
        .iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let preview: String = ["content", "newString", "text"]
        .iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .unwrap_or("")
        .chars()
        .take(80)
        .collect::<String>()
        .replace('\n', "⏎");
    format!(
        "{}  {}  {}  {}{}",
        s(a.get("id")),
        s(a.get("exposed")),
        target,
        if preview.is_empty() { "" } else { "« " },
        if preview.is_empty() {
            String::new()
        } else {
            format!("{preview} »")
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn route_labels_cover_target_and_cost_basis() {
        let route = json!({"tier": "cerebras", "model": "gpt-oss-120b",
                           "billing": "metered", "cost_usd": 0.0042,
                           "cost_kind": "actual"});
        assert_eq!(
            route_target_label(&route).as_deref(),
            Some("via cerebras/gpt-oss-120b")
        );
        assert_eq!(route_cost_label(&route).as_deref(), Some("$0.0042"));

        let estimated = json!({"tier": "cerebras", "billing": "metered",
                              "cost_usd": 0.001, "cost_kind": "estimate"});
        assert_eq!(route_cost_label(&estimated).as_deref(), Some("~$0.0010"));

        // Metered with no reported figure is honest, not zero.
        let unknown = json!({"tier": "cerebras", "billing": "metered"});
        assert_eq!(route_cost_label(&unknown).as_deref(), Some("従量"));

        for (billing, label) in [
            ("subscription", "サブスク"),
            ("free_tier", "無料枠"),
            ("local", "local"),
        ] {
            let route = json!({"tier": "x", "billing": billing});
            assert_eq!(route_cost_label(&route).as_deref(), Some(label));
        }

        // Undeclared plan: unknown, never rendered as free.
        assert_eq!(route_cost_label(&json!({"tier": "x"})), None);
        // But an actual billed amount still shows even without a class.
        let billed = json!({"tier": "x", "cost_usd": 0.002});
        assert_eq!(route_cost_label(&billed).as_deref(), Some("$0.0020"));

        assert_eq!(route_target_label(&json!({})), None);
        assert_eq!(
            route_target_label(&json!({"tier": "hai"})).as_deref(),
            Some("via hai")
        );
    }

    #[test]
    fn route_cache_label_reports_hits_only_when_reported() {
        assert_eq!(
            route_cache_label(&json!({"prompt_tokens": 60, "cached_tokens": 40})).as_deref(),
            Some("cached=40 hit=40%")
        );
        // A reported zero hit is still information, not silence.
        assert_eq!(
            route_cache_label(&json!({"prompt_tokens": 100, "cached_tokens": 0})).as_deref(),
            Some("cached=0 hit=0%")
        );
        // Without prompt tokens the count alone still shows.
        assert_eq!(
            route_cache_label(&json!({"cached_tokens": 7})).as_deref(),
            Some("cached=7 hit=100%")
        );
        // Unreported → no label at all.
        assert_eq!(route_cache_label(&json!({"prompt_tokens": 100})), None);
    }

    #[test]
    fn intercom_storage_degrades_an_enabled_node_only() {
        let mut status = json!({"routing": {
            "active_primary":"local", "tiers":{"local":{"healthy":true}}
        }, "intercom":{"enabled":true, "storage":"ready"}});
        assert!(render(&status).1);
        for problem in ["unreadable", "pending", "write_failed"] {
            status["intercom"]["storage"] = json!(problem);
            let (text, ok) = render(&status);
            assert!(!ok);
            assert!(text.contains(problem));
        }
        status["intercom"]["enabled"] = json!(false);
        assert!(render(&status).1);
    }

    #[test]
    fn local_node_does_not_require_a_hai_subscription() {
        let mut status = json!({"routing":{
            "active_primary":"local", "tiers":{"local":{"healthy":true}}
        }});
        let (text, ok) = render(&status);
        assert!(ok);
        assert!(!text.contains("HAI  ["));
        status["routing"]["tiers"]["hai"] = json!({"healthy": false});
        assert!(!render(&status).1);
        status["routing"]["tiers"]["hai"]["healthy"] = json!(true);
        assert!(render(&status).1);
        status["routing"]["active_primary"] = Value::Null;
        assert!(!render(&status).1);
    }

    #[test]
    fn interoception_attachment_preserves_existing_fields_and_exit_code() {
        let status = json!({
            "node": {"node": "pi", "role": "continuity"},
            "routing": {
                "tiers": {
                    "local": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z"}
                },
                "completions": {"local": {"observations": 4, "failures": 0}},
                "cost_guard": {"session_usd": 0.1, "session_remaining_usd": 9.9},
            },
            "peers": {"mac": {"healthy": true}},
            "nas": {"configured": true, "probe": {"healthy": true}, "spool_warn": false},
            "memory_stall": {"state": "ok"},
            "generated_at": "2026-12-01T00:00:00Z",
        });
        let (_, before) = render(&status);
        let mut attached = status.clone();
        assert!(attach_interoception(&mut attached));
        assert_eq!(attached["node"], status["node"]);
        assert_eq!(attached["routing"], status["routing"]);
        assert_eq!(attached["peers"], status["peers"]);
        assert_eq!(attached["generated_at"], status["generated_at"]);
        let block = &attached[INTEROCEPTION_KEY];
        assert_eq!(block["sleep_pressure_high"], false);
        assert_eq!(block["degrade_to_reflex"], false);
        assert_eq!(block["maintenance_actions"], json!([]));
        assert!(render(&attached).0.contains("INTEROCEPTION"));
        // Evidence about the body never rewrites the operational verdict.
        assert_eq!(render(&attached).1, before);
    }
}

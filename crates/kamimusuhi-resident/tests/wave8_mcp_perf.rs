//! Wave 8: MCP catalog, read-cache, judge-cache and peer-dispatch costs.
//!
//! The laptop profile has 340+ MCP tools (287 from fio alone). Every lookup
//! used to deep-clone the whole `Vec<McpTool>` — megabytes of JSON schema —
//! and every `judge_required` call paid a full LLM round-trip. These tests
//! prove the O(1) index, the short-TTL read and verdict caches, and direct
//! owner-first peer dispatch, and print the measured latency and speedup
//! with `-- --nocapture`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kamimusuhi_resident::mcp::{McpServer, McpServerConfig};
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use kamimusuhi_resident::{judge, tools};
use kamimusuhi_testkit::{FixtureResponse, FixtureServer};
use serde_json::{Value, json};

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

fn server_config(
    name: &str,
    script: &str,
    env: HashMap<String, String>,
    read_only: bool,
    description: Option<String>,
) -> McpServerConfig {
    McpServerConfig {
        name: name.to_owned(),
        command: "python3".to_owned(),
        args: vec!["-c".to_owned(), script.to_owned()],
        env,
        cwd: None,
        read_only,
        allow: Vec::new(),
        deny: Vec::new(),
        call_timeout_secs: 20,
        description,
        approval_required: Vec::new(),
        judge_required: Vec::new(),
        after_approved: None,
    }
}

fn raw_json(body: &Value) -> FixtureResponse {
    let body = body.to_string();
    FixtureResponse::RawHttp {
        response: format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    }
}

/// A 300-tool stdio server: read-only annotations, noisy `$schema`, and a
/// long operator note the catalog must not repeat per tool.
const BENCH_SERVER: &str = r#"
import json, sys
tools = [{
    "name": "tool_%d" % i,
    "description": "benchmark tool " + "x" * 120,
    "inputSchema": {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "arg_%d" % j: {"type": "string", "description": "y" * 80}
            for j in range(4)
        },
    },
    "annotations": {"readOnlyHint": True},
} for i in range(300)]
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
             "serverInfo": {"name": "bench", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": tools}
    elif m["method"] == "tools/call":
        r = {"content": [{"type": "text", "text": "ok"}]}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

#[test]
fn find_tool_is_o1_and_never_clones_the_catalog() {
    let dir = tempfile::tempdir().expect("tempdir");
    let note = "Prefer the shortest tool that answers the question. ".repeat(12);
    let server = McpServer::new(
        server_config(
            "bench",
            BENCH_SERVER,
            HashMap::new(),
            false,
            Some(note.clone()),
        ),
        dir.path().to_path_buf(),
    );
    server
        .call("tool_0", &json!({}))
        .expect("initialise the catalog");

    assert_eq!(
        server
            .find_tool("mcp__bench__tool_0")
            .map(|t| t.exposed.clone()),
        Some("mcp__bench__tool_0".to_owned())
    );
    assert!(server.find_tool("mcp__bench__missing").is_none());
    assert!(
        server.catalog_version() >= 1,
        "refresh did not bump the version"
    );
    assert!(
        server.is_read_only("tool_0"),
        "readOnlyHint was not recorded"
    );

    let first = server.find_tool("mcp__bench__tool_0").expect("tool");
    let second = server.find_tool("mcp__bench__tool_0").expect("tool");
    assert!(
        Arc::ptr_eq(&first, &second),
        "find_tool returned a fresh catalog allocation"
    );

    // Definitions are pre-built once; the Arc is stable across calls and the
    // top-level `$schema` noise was stripped.
    let definitions = server.tool_definitions_arc();
    assert_eq!(definitions.len(), 300);
    assert!(
        Arc::ptr_eq(&definitions, &server.tool_definitions_arc()),
        "definitions were rebuilt on lookup"
    );
    for definition in definitions.iter() {
        assert!(
            definition["function"]["parameters"]
                .get("$schema")
                .is_none(),
            "noisy $schema survived compaction"
        );
    }

    // The repeated operator note is a one-line, <=160-char suffix; the full
    // note stays on `mcp_servers` metadata.
    let description = first.definition["function"]["description"]
        .as_str()
        .expect("description");
    let suffix = description
        .split_once("[Operator note] ")
        .map(|(_, suffix)| suffix)
        .expect("operator note missing");
    assert!(suffix.chars().count() <= 160, "note suffix: {suffix:?}");
    assert!(
        note.starts_with(suffix),
        "the suffix is not a prefix of the full note"
    );

    const LOOKUPS: usize = 400;
    let started = Instant::now();
    for i in 0..LOOKUPS {
        let name = format!("mcp__bench__tool_{}", i % 300);
        assert!(server.find_tool(&name).is_some());
    }
    let indexed = started.elapsed() / LOOKUPS as u32;

    let started = Instant::now();
    for i in 0..LOOKUPS {
        let name = format!("mcp__bench__tool_{}", i % 300);
        let found = server.tools().into_iter().find(|tool| tool.exposed == name);
        assert!(found.is_some());
    }
    let cloned = started.elapsed() / LOOKUPS as u32;

    let speedup = cloned.as_secs_f64() / indexed.as_secs_f64().max(1e-9);
    println!("catalog: 300 tools, {LOOKUPS} lookups each");
    println!("  find_tool (Arc index):     {:>10.2} µs", micros(indexed));
    println!(
        "  tools() clone + scan:      {:>10.2} µs   {speedup:.0}x slower",
        micros(cloned)
    );
    assert!(
        indexed * 100 < cloned,
        "indexed lookup {indexed:?} is not 100x faster than cloning {cloned:?}"
    );
}

/// A counter-backed server: every `tools/call` appends a line, so a cached
/// result is observable as "no extra subprocess RPC".
const CACHE_SERVER: &str = r#"
import json, os, sys
counter = os.environ["MCP_COUNTER_FILE"]
calls = {}
tools = [
    {"name": "peek", "description": "read", "inputSchema": {"type": "object"},
     "annotations": {"readOnlyHint": True}},
    {"name": "poke", "description": "write", "inputSchema": {"type": "object"}},
]
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
             "serverInfo": {"name": "cache", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": tools}
    elif m["method"] == "tools/call":
        name = m["params"]["name"]
        with open(counter, "a") as f:
            f.write(name + "\n")
        calls[name] = calls.get(name, 0) + 1
        r = {"content": [{"type": "text", "text": json.dumps({"name": name, "n": calls[name]})}]}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

fn counter_lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn read_only_results_are_cached_until_a_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let counter = dir.path().join("calls.txt");
    let mut env = HashMap::new();
    env.insert(
        "MCP_COUNTER_FILE".to_owned(),
        counter.to_string_lossy().into_owned(),
    );
    let server = McpServer::new(
        server_config("cache", CACHE_SERVER, env, false, None),
        dir.path().to_path_buf(),
    );

    let first = server
        .call("peek", &json!({"b": 2, "a": 1}))
        .expect("first read");
    assert_eq!(counter_lines(&counter), 1);
    assert!(server.is_read_only("peek"));
    assert!(!server.is_read_only("poke"));

    // Same arguments in a different object order → canonical key match, no
    // subprocess RPC.
    let started = Instant::now();
    for _ in 0..500 {
        let hit = server
            .call("peek", &json!({"a": 1, "b": 2}))
            .expect("cached read");
        assert_eq!(hit, first);
    }
    let hit = started.elapsed() / 500;
    assert_eq!(counter_lines(&counter), 1, "cache hit re-ran the tool");

    // A write on the same server clears every read-only result.
    server.call("poke", &json!({})).expect("write");
    assert_eq!(counter_lines(&counter), 2);
    let after_write = server
        .call("peek", &json!({"b": 2, "a": 1}))
        .expect("read after write");
    assert_eq!(
        counter_lines(&counter),
        3,
        "write did not invalidate the cache"
    );
    assert_ne!(after_write, first, "stale read survived a write");

    println!("read-only MCP cache: 500 hits");
    println!("  cache hit:                 {:>10.2} µs", micros(hit));
    println!("  extra subprocess RPCs:     0");
    assert!(hit < Duration::from_millis(5), "cache hit took {hit:?}");
}

fn judge_reply(content: &str) -> FixtureResponse {
    raw_json(&json!({"choices": [{"message": {"role": "assistant",
        "content": content}, "finish_reason": "stop"}]}))
}

fn judge_shared(judge_url: &str) -> (Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = serde_json::from_value(json!({
        "node": {"id": "test", "role": "continuity", "listen": "127.0.0.1:0"},
        "paths": {"root": dir.path()},
        "tiers": [{"name": "hai", "billing": "subscription",
                   "base_url": judge_url, "model": "judge-model",
                   "privacy_ok_for_private_memory": true}]
    }))
    .expect("config");
    let spool = Spool::new(dir.path().join("spool"), "test").expect("spool");
    (Shared::new(config, spool, 1, None), dir)
}

#[test]
fn judge_allow_verdicts_are_cached_per_endpoint_and_arguments() {
    let server = FixtureServer::always(judge_reply("ALLOW")).expect("fixture");
    let (shared, _dir) = judge_shared(&server.base_url());

    assert!(matches!(
        judge::check(
            &shared,
            "computer_mac",
            "screenshot",
            "save screen",
            &json!({"x": 1, "y": 2}),
        ),
        judge::Verdict::Allow
    ));
    assert_eq!(server.request_count(), 1, "first call skipped the judge");

    let started = Instant::now();
    for _ in 0..500 {
        assert!(matches!(
            judge::check(
                &shared,
                "computer_mac",
                "screenshot",
                "save screen",
                // Reordered keys are the same canonical arguments.
                &json!({"y": 2, "x": 1}),
            ),
            judge::Verdict::Allow
        ));
    }
    let hit = started.elapsed() / 500;
    assert_eq!(server.request_count(), 1, "cached verdict hit the judge");

    // Different arguments must still be judged.
    assert!(matches!(
        judge::check(
            &shared,
            "computer_mac",
            "screenshot",
            "save screen",
            &json!({"x": 9, "y": 2}),
        ),
        judge::Verdict::Allow
    ));
    assert_eq!(server.request_count(), 2);
    // A different tool identity is a different question.
    assert!(matches!(
        judge::check(
            &shared,
            "computer_mac",
            "click",
            "click at x,y",
            &json!({"x": 9, "y": 2}),
        ),
        judge::Verdict::Allow
    ));
    assert_eq!(server.request_count(), 3);

    // A second deployment (different tier endpoint) never reuses the first
    // fixture's verdict.
    let other = FixtureServer::always(judge_reply("ALLOW")).expect("fixture");
    let (other_shared, _other_dir) = judge_shared(&other.base_url());
    assert!(matches!(
        judge::check(
            &other_shared,
            "computer_mac",
            "screenshot",
            "save screen",
            &json!({"x": 1, "y": 2}),
        ),
        judge::Verdict::Allow
    ));
    assert_eq!(other.request_count(), 1, "verdict leaked across endpoints");
    assert_eq!(server.request_count(), 3);

    // Deny is a decision too: cached briefly, but never escalated.
    let deny = FixtureServer::always(judge_reply("DENY 危険な削除")).expect("fixture");
    let (deny_shared, _deny_dir) = judge_shared(&deny.base_url());
    for _ in 0..2 {
        assert!(matches!(
            judge::check(
                &deny_shared,
                "fs",
                "remove",
                "remove",
                &json!({"path": "/"})
            ),
            judge::Verdict::Deny(_)
        ));
    }
    assert_eq!(deny.request_count(), 1, "deny was not cached");

    println!("judge verdict cache: 500 hits");
    println!("  cache hit:                 {:>10.2} µs", micros(hit));
    println!("  extra judge HTTP calls:    0");
    assert!(hit < Duration::from_millis(5), "cache hit took {hit:?}");
}

fn peer_listing(node: &str) -> Value {
    json!({
        "tools": [{"type": "function", "function": {
            "name": format!("mcp__{node}__search"), "description": format!("{node} search"),
            "parameters": {"type": "object"}}}],
        "mcp_servers": [{"name": node, "node": node, "state": "running", "tools": 1}],
    })
}

fn mark_healthy(shared: &Shared, peer: &str) {
    shared
        .peers
        .write()
        .expect("peers")
        .entry(peer.to_owned())
        .or_default()
        .record(Ok(json!({"ok": true})), 1);
}

fn requests_to(server: &FixtureServer, path: &str) -> usize {
    server
        .requests()
        .iter()
        .filter(|request| request.path == path)
        .count()
}

#[test]
fn peer_tool_lists_are_cached_and_dispatch_directly_to_the_owner() {
    let alpha = FixtureServer::always(raw_json(&peer_listing("alpha"))).expect("alpha");
    let beta = FixtureServer::always(raw_json(&peer_listing("beta"))).expect("beta");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = serde_json::from_value(json!({
        "node": {"id": "test", "role": "continuity", "listen": "127.0.0.1:0"},
        "paths": {"root": dir.path()},
        "peers": [
            {"id": "alpha", "role": "cognition", "url": format!("http://127.0.0.1:{}", alpha.port())},
            {"id": "beta", "role": "cognition", "url": format!("http://127.0.0.1:{}", beta.port())},
        ]
    }))
    .expect("config");
    let spool = Spool::new(dir.path().join("spool"), "test").expect("spool");
    let shared = Shared::new(config, spool, 1, None);
    mark_healthy(&shared, "alpha");
    mark_healthy(&shared, "beta");

    let started = Instant::now();
    let first = tools::list_with(&shared, false);
    let cold = started.elapsed();
    let names: Vec<&str> = first["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"mcp__alpha__search"));
    assert!(names.contains(&"mcp__beta__search"));
    assert_eq!(requests_to(&alpha, "/v1/tools/list"), 1);
    assert_eq!(requests_to(&beta, "/v1/tools/list"), 1);

    // A second turn reuses both listings: no new tools/list requests.
    let started = Instant::now();
    let second = tools::list_with(&shared, false);
    let warm = started.elapsed();
    assert_eq!(requests_to(&alpha, "/v1/tools/list"), 1);
    assert_eq!(requests_to(&beta, "/v1/tools/list"), 1);
    assert_eq!(second["tools"], first["tools"]);

    // The call goes to beta first (its owner), not to alpha by config order.
    let alpha_before = alpha.request_count();
    let beta_before = beta.request_count();
    let (status, reply) = tools::call(
        &shared,
        &json!({"name": "mcp__beta__search", "arguments": {}}),
        None,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        alpha.request_count(),
        alpha_before,
        "alpha was probed first"
    );
    assert_eq!(beta.request_count(), beta_before + 1);
    assert_eq!(
        beta.requests().last().map(|request| request.path.as_str()),
        Some("/v1/tools/call")
    );

    let speedup = cold.as_secs_f64() / warm.as_secs_f64().max(1e-9);
    println!("peer tool list: 2 healthy peers");
    println!("  cold (parallel fetch):     {:>10.2} µs", micros(cold));
    println!(
        "  warm (cached):             {:>10.2} µs   {speedup:.1}x faster",
        micros(warm)
    );
    println!("  direct owner hops:         1 (beta), alpha untouched");
}

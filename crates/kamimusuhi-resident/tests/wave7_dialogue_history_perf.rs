//! Wave 7: the multi-day dialogue-history subject prefilter.
//!
//! `GET /dialogue/history` used to `serde_json::from_str::<Value>` every line
//! of the recent journal — all subjects, all days — and only then filter to
//! the requested subject. It now reads the top-level subject and timestamp
//! with a borrowed header. Only matches, wildcard requests and records the
//! header cannot classify need a full JSON tree.
//!
//! This builds a 50-subject, four-day journal (5,500+ JSONL records with the
//! nested `route`/`background`/`tool_calls` shapes the daemon writes), proves
//! the prefiltered reply is identical to the old parse-everything pipeline —
//! including JSON-escaped subjects and messages — and prints the cold-vs-
//! filtered latency. Timings print with `-- --nocapture`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use kamimusuhi_resident::config::Config;
use kamimusuhi_resident::dialogue::history;
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use kamimusuhi_resident::util::{call_with_timeout, iso8601};
use serde_json::{Value, json};

const SUBJECTS: usize = 50;
const TURNS_PER_SUBJECT: usize = 55;
const DAYS: usize = 4;
const TARGET: &str = "subject-07";
const BASE_TS: u64 = 1_795_000_000;

fn shared(dir: &Path) -> Shared {
    let config: Config = serde_json::from_value(json!({
        "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
        "paths": {"root": dir},
    }))
    .expect("config");
    config.validate().expect("valid");
    let spool = Spool::new(dir.join("spool"), "pi").expect("spool");
    Shared::new(config, spool, 1, None)
}

/// One answered turn with the nested shapes the daemon journals.
fn answered(subject: &str, turn: usize, task: &str, ts: &str) -> Value {
    json!({
        "kind": "answered",
        "subject": subject,
        "task_id": task,
        "latency_ms": 900 + (turn as u64 % 400),
        "message": format!("{subject} からの依頼 {turn}: 先週の調査メモを要約して、次に進める作業を整理してください。"),
        "response": format!(
            "了解しました。{turn} 番目のターンとして、調査メモの要点を3つに整理し、\
             次の作業を提案します。必要なら参照データを確認してから続けます。"
        ),
        "turn_id": format!("turn-{turn:05}"),
        "session_id": format!("session-{}", turn % 7),
        "individual_id": "mio",
        "tool_calls": [
            {"name": "library_search", "args": {"query": format!("note {turn}")}},
            {"name": "obsidian_read", "args": {"path": format!("notes/{turn}.md")}},
        ],
        "background": {
            "state": "started",
            "tasks": [{"id": format!("deleg-{turn:05}"), "executor": "opencode"}],
        },
        "route": {
            "tier": "primary",
            "model": "model-x",
            "billing": "subscription",
            "latency_ms": 700,
            "prompt_tokens": 1_200,
            "completion_tokens": 300,
            "cached_tokens": 800,
            "cache_write_tokens": 0,
            "cost_usd": 0.0012,
            "cost_kind": "metered",
        },
        "id": format!("pi-{turn:05}-a"),
        "ts": ts,
        "node": "pi",
    })
}

fn received(subject: &str, turn: usize, task: &str, ts: &str) -> Value {
    json!({
        "kind": "received",
        "subject": subject,
        "task_id": task,
        "message": format!("{subject} からの依頼 {turn}: 先週の調査メモを要約して、次に進める作業を整理してください。"),
        "id": format!("pi-{turn:05}-r"),
        "ts": ts,
        "node": "pi",
    })
}

/// Four day-files with 50 interleaved subjects plus the awkward records a real
/// journal picks up: escapes, a `\uXXXX` subject, a reordered object, a
/// decoy value that survives the byte test, and a truncated line.
fn journal() -> Vec<Vec<String>> {
    let turns = SUBJECTS * TURNS_PER_SUBJECT;
    let mut days: Vec<Vec<String>> = vec![Vec::new(); DAYS];
    for turn in 0..turns {
        let subject = format!("subject-{:02}", turn % SUBJECTS);
        let task = format!("task-{turn:05}");
        let received_ts = iso8601(BASE_TS + turn as u64 * 2);
        let answered_ts = iso8601(BASE_TS + turn as u64 * 2 + 1);
        let day = turn * DAYS / turns;
        days[day].push(
            serde_json::to_string(&received(&subject, turn, &task, &received_ts)).expect("json"),
        );
        days[day].push(
            serde_json::to_string(&answered(&subject, turn, &task, &answered_ts)).expect("json"),
        );
    }

    let tail_ts = iso8601(BASE_TS + turns as u64 * 2 + 100);
    let last = DAYS - 1;

    // The target's message and response carry quotes, a newline and a
    // backslash: JSON escapes that the prefilter must not confuse.
    let mut escaped = answered(TARGET, 99_001, "task-escaped", &tail_ts);
    escaped["message"] = json!("引用 \"subject-07\" と改行\nとバックスラッシュ \\ を含む依頼");
    escaped["response"] = json!("了解 \"quoted\"\n二行目 \\ 終わり");
    escaped["id"] = json!("pi-escaped-a");
    escaped["routes"] = json!([{"stage":"generation", "tier":"primary"}]);
    escaped["routes_truncated"] = json!(true);
    days[last].push(serde_json::to_string(&escaped).expect("json"));

    // A subject written with a `\uXXXX` escape: only a full parse may read it.
    days[last].push(format!(
        "{{\"kind\":\"answered\",\"subject\":\"\\u0075nicode\",\"task_id\":\"task-unicode\",\
         \"message\":\"escaped subject\",\"response\":\"kept\",\"id\":\"pi-unicode\",\
         \"ts\":\"{tail_ts}\",\"node\":\"pi\"}}"
    ));

    // A subject that itself contains a quote.
    let quoted = answered("odd\"quote", 99_002, "task-quoted", &tail_ts);
    days[last].push(serde_json::to_string(&quoted).expect("json"));

    // Fields out of the shape the fast reader proves: full parse fallback.
    days[last].push(format!(
        "{{\"subject\":\"reordered\",\"kind\":\"answered\",\"task_id\":\"task-reordered\",\
         \"message\":\"subject first\",\"response\":\"still found\",\"id\":\"pi-reordered\",\
         \"ts\":\"{tail_ts}\",\"node\":\"pi\"}}"
    ));

    // The target name quoted in another field: parses, then is filtered out.
    let decoy = answered("decoy", 99_003, "task-decoy", &tail_ts);
    days[last].push(
        serde_json::to_string(&decoy)
            .expect("json")
            .replace("\"turn_id\":\"turn-99003\"", "\"turn_id\":\"subject-07\""),
    );

    // Both pipelines should skip the truncated line and signal a partial result.
    days[last].push("{\"kind\":\"answered\",\"subject\":\"subject-07\"".to_owned());

    days
}

fn write_days(shared: &Shared, days: &[Vec<String>]) -> usize {
    let dir = shared
        .spool
        .root()
        .join("conversations/dialogue")
        .join(&shared.config.node.id);
    std::fs::create_dir_all(&dir).expect("journal dir");
    let mut lines = 0usize;
    for (index, day) in days.iter().enumerate() {
        let name = format!("2026-11-{:02}.jsonl", 27 + index);
        let mut text = day.join("\n");
        text.push('\n');
        std::fs::write(dir.join(name), text).expect("journal file");
        lines += day.len();
    }
    lines
}

/// The pre-optimisation pipeline: parse every line, then run the same fold.
/// Used as both the equivalence oracle and the cold timing baseline.
fn reference_history(shared: &Shared, request: &Value) -> Value {
    let subject = request["subject"]
        .as_str()
        .unwrap_or("local-user")
        .to_owned();
    let limit = usize::try_from(request["limit"].as_u64().unwrap_or(40))
        .unwrap_or(40)
        .clamp(1, 200);
    let node = shared.config.node.id.clone();
    let spool_dir = shared
        .spool
        .root()
        .join("conversations/dialogue")
        .join(&node);
    let nas_dir = shared
        .config
        .nas
        .as_ref()
        .filter(|_| shared.nas_healthy())
        .map(|n| n.root.join("conversations/dialogue").join(&node));
    let collected = call_with_timeout(Duration::from_secs(8), move || {
        let mut lines: Vec<(String, String)> = Vec::new();
        for dir in nas_dir.into_iter().chain(std::iter::once(spool_dir)) {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
            files.sort();
            for file in files.iter().rev().take(4) {
                if let Ok(text) = std::fs::read_to_string(file) {
                    for line in text.lines() {
                        lines.push((file.display().to_string(), line.to_owned()));
                    }
                }
            }
        }
        lines
    })
    .unwrap_or_default();
    let record_count = collected.len();
    let mut parsed: Vec<Value> = collected
        .into_iter()
        .filter_map(|(_, line)| serde_json::from_str::<Value>(&line).ok())
        .collect();
    let partial = parsed.len() != record_count;
    let mut latest_by_subject: BTreeMap<String, String> = BTreeMap::new();
    for v in &parsed {
        if let Some(sub) = v["subject"].as_str().filter(|s| !s.is_empty()) {
            let ts = v["ts"].as_str().unwrap_or("");
            let entry = latest_by_subject.entry(sub.to_owned()).or_default();
            if ts >= entry.as_str() {
                *entry = ts.to_owned();
            }
        }
    }
    let mut subjects_with_ts: Vec<(String, String)> = latest_by_subject.into_iter().collect();
    subjects_with_ts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let subjects: Vec<String> = subjects_with_ts.into_iter().map(|(s, _)| s).collect();

    let all_subjects = matches!(subject.as_str(), "*" | "all");
    let mut seen = std::collections::HashSet::new();
    let all: Vec<Value> = parsed
        .drain(..)
        .filter(|v| all_subjects || v["subject"].as_str() == Some(subject.as_str()))
        .filter(|v| seen.insert(v["id"].as_str().unwrap_or("").to_owned()))
        .collect();
    let answered: std::collections::HashSet<String> = all
        .iter()
        .filter(|v| v["kind"].as_str() != Some("received"))
        .filter_map(|v| v["task_id"].as_str().map(str::to_owned))
        .collect();
    let mut turns: Vec<Value> = all
        .into_iter()
        .filter(|v| {
            v["kind"].as_str() != Some("received")
                || !answered.contains(v["task_id"].as_str().unwrap_or(""))
        })
        .collect();
    turns.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    let start = turns.len().saturating_sub(limit);
    let turns: Vec<Value> = turns[start..]
        .iter()
        .map(|t| {
            json!({"ts": t["ts"], "kind": t["kind"].as_str().unwrap_or("answered"),
                   "subject": t["subject"],
                   "task_id": t["task_id"], "message": t["message"],
                   "response": t["response"], "error": t["error"],
                   "latency_ms": t["latency_ms"], "tool_calls": t["tool_calls"],
                   "background": t["background"], "route": t["route"],
                   "routes": t["routes"], "routes_truncated": t["routes_truncated"]})
        })
        .collect();
    json!({"subject": subject, "subjects": subjects, "turns": turns, "partial":partial})
}

fn median(samples: Vec<Duration>) -> Duration {
    let mut sorted = samples;
    sorted.sort();
    sorted[sorted.len() / 2]
}

fn timed<T>(f: impl FnOnce() -> T) -> (Duration, T) {
    let started = Instant::now();
    let out = f();
    (started.elapsed(), out)
}

#[test]
fn filtered_history_is_identical_to_a_full_parse_and_much_faster() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = shared(dir.path());
    let days = journal();
    let written = write_days(&shared, &days);
    assert!(
        written >= 5_000,
        "fixture should exercise a multi-day journal, got {written} lines"
    );

    // Exact equivalence for the target, escape-heavy subjects, fallback
    // shapes, and the wildcard query.
    for subject in [
        TARGET,
        "unicode",
        "odd\"quote",
        "reordered",
        "decoy",
        "subject-00",
        "*",
    ] {
        let request = json!({"subject": subject, "limit": 200});
        let (status, got) = history(&shared, &request);
        assert_eq!(status, 200);
        let want = reference_history(&shared, &request);
        assert_eq!(
            got, want,
            "history for {subject:?} differs from a full parse"
        );
    }

    // The escaped pair really did round-trip through the prefiltered path.
    let (_, body) = history(&shared, &json!({"subject": TARGET, "limit": 200}));
    assert_eq!(body["partial"], true);
    let turns = body["turns"].as_array().expect("turns");
    let escaped = turns
        .iter()
        .find(|t| t["task_id"] == json!("task-escaped"))
        .expect("escaped turn present");
    assert_eq!(escaped["routes"][0]["stage"], "generation");
    assert_eq!(escaped["routes_truncated"], true);
    assert_eq!(
        escaped["response"],
        json!("了解 \"quoted\"\n二行目 \\ 終わり"),
        "escaped response changed"
    );
    assert!(
        body["subjects"]
            .as_array()
            .expect("subjects")
            .contains(&json!("unicode")),
        "the `\\u`-escaped subject's discovery was lost"
    );

    // Cold: the old read-everything-and-parse pipeline. Filtered: the header
    // prefilter. Both include the same bounded-read thread.
    let request = json!({"subject": TARGET, "limit": 200});
    let cold = median(
        (0..7)
            .map(|_| timed(|| reference_history(&shared, &request)).0)
            .collect(),
    );
    let filtered = median(
        (0..9)
            .map(|_| {
                let (took, (status, _body)) = timed(|| history(&shared, &request));
                assert_eq!(status, 200);
                took
            })
            .collect(),
    );

    let micros = |d: Duration| d.as_secs_f64() * 1e6;
    let ratio = cold.as_secs_f64() / filtered.as_secs_f64().max(1e-9);
    println!("dialogue history: {written} JSONL records, {SUBJECTS} subjects, {DAYS} days");
    println!("  cold (parse every line):  {:>10.1} µs", micros(cold));
    println!(
        "  filtered (header check):  {:>10.1} µs   {ratio:.1}x faster",
        micros(filtered)
    );
    // Debug builds make the borrowed head reader ~10x more expensive than it
    // is in release, so the request-level win is bounded by subject discovery
    // (every line still has to be read for the `subjects` list). Ask for a
    // clear margin without assuming a particular machine.
    assert!(
        filtered * 4 < cold * 3,
        "prefilter {filtered:?} is not clearly faster than a full parse {cold:?}"
    );
}

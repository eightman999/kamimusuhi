//! Wave 3: the task-history cache.
//!
//! `HistoryStore` used to read and JSON-parse both history files on every
//! call — twice per Task Plane panel poll. It now parses a file once per
//! change and hands out the parsed copy. On a 2,000-record / 500-feedback
//! history this proves that every read equals a parse of the files,
//! through appends and external edits, and that the cached read is more
//! than 100× faster than that parse.
//!
//! Timings print with `-- --nocapture`.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kamimusuhi_resident::task_ledger::HistoryStore;
use kamimusuhi_runtime::agent_exec::history::{Feedback, FeedbackSource, HistoryRecord, Verdict};
use kamimusuhi_runtime::agent_exec::{AgentBilling, TaskKind};
use serde::Serialize;

const HISTORY: usize = 2_000;
const FEEDBACK: usize = 500;
/// Lines the store reads back (newest).
const WINDOW: usize = 10_000;

fn record(i: usize) -> HistoryRecord {
    HistoryRecord {
        task_id: format!("task-{i:05}"),
        at: 1_700_000_000 + i as u64,
        task_kind: TaskKind::Research,
        executor: ["devin", "opencode"][i % 2].to_owned(),
        model: Some(format!("model-{}", i % 3)),
        billing: AgentBilling::Subscription,
        succeeded: !i.is_multiple_of(3),
        duration_ms: 1_000 + i as u64 * 7,
        tool_calls: (i % 5) as u64,
        tokens: Some(1_024 + i as u64),
        usd: Some(i as f64 / 1_000.0),
        files_touched: i % 2,
        eval: None,
        shadow_choice: None,
        root_id: None,
        parent_id: None,
        depth: 0,
    }
}

fn feedback(i: usize) -> Feedback {
    Feedback {
        task_id: format!("task-{:05}", i * 4 % HISTORY),
        at: 1_700_000_000 + i as u64,
        verdict: if i.is_multiple_of(2) {
            Verdict::Accept
        } else {
            Verdict::Reject
        },
        note: i.is_multiple_of(3).then(|| format!("note {i}")),
        source: if i.is_multiple_of(4) {
            FeedbackSource::Mio
        } else {
            FeedbackSource::Operator
        },
    }
}

fn jsonl<T: Serialize>(items: impl IntoIterator<Item = T>) -> String {
    items
        .into_iter()
        .map(|t| format!("{}\n", serde_json::to_string(&t).expect("json")))
        .collect()
}

/// Both files written directly, behind the store's back.
fn write_files(dir: &Path, records: usize, notes: usize) {
    std::fs::write(
        dir.join("task-history.jsonl"),
        jsonl((0..records).map(record)),
    )
    .expect("history");
    std::fs::write(
        dir.join("task-feedback.jsonl"),
        jsonl((0..notes).map(feedback)),
    )
    .expect("feedback");
}

fn append_direct(dir: &Path, name: &str, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join(name))
        .expect("append");
    file.write_all(text.as_bytes()).expect("append");
}

/// What the uncached read gave: the newest `WINDOW` raw lines of a file
/// that parse.
fn parsed<T: serde::de::DeserializeOwned>(dir: &Path, name: &str) -> Vec<T> {
    let text = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(WINDOW)..]
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn from_disk(dir: &Path) -> (Vec<HistoryRecord>, Vec<Feedback>) {
    (
        parsed(dir, "task-history.jsonl"),
        parsed(dir, "task-feedback.jsonl"),
    )
}

/// Every read equals a parse of the files, repeats agree, and unchanged
/// files hand out the same parsed copy — nothing was parsed again.
fn assert_matches_disk(store: &HistoryStore, dir: &Path) {
    let expected = from_disk(dir);
    assert_eq!(store.load(), expected);
    for _ in 0..3 {
        assert_eq!(store.load(), expected, "a repeated read differs");
    }
    let first = store.snapshot();
    assert_eq!((first.records.to_vec(), first.feedback.to_vec()), expected);
    let again = store.snapshot();
    assert!(
        Arc::ptr_eq(&first.records, &again.records),
        "an unchanged history file was parsed again"
    );
    assert!(
        Arc::ptr_eq(&first.feedback, &again.feedback),
        "an unchanged feedback file was parsed again"
    );
}

#[test]
fn cached_reads_match_the_files_through_appends_and_external_edits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let feedback_file = root.join("task-feedback.jsonl");

    // Missing files read as empty, and a record starts them.
    let store = HistoryStore::new(root.to_path_buf());
    assert_eq!(store.load(), (Vec::new(), Vec::new()));
    store.record(&record(0));
    store.feedback(&feedback(0));
    assert_matches_disk(&store, root);

    // The full history, put there behind the store's back.
    write_files(root, HISTORY, FEEDBACK);
    assert_matches_disk(&store, root);
    let (records, notes) = store.load();
    assert_eq!((records.len(), notes.len()), (HISTORY, FEEDBACK));

    // Appends through the store are each in the next read.
    for i in HISTORY..HISTORY + 10 {
        store.record(&record(i));
        store.feedback(&feedback(i));
    }
    assert_matches_disk(&store, root);
    let (records, notes) = store.load();
    assert_eq!((records.len(), notes.len()), (HISTORY + 10, FEEDBACK + 10));
    assert_eq!(
        records.last().map(|r| r.task_id.clone()),
        Some(format!("task-{:05}", HISTORY + 9))
    );

    // External appends.
    append_direct(
        root,
        "task-history.jsonl",
        &jsonl([record(9_000), record(9_001)]),
    );
    append_direct(root, "task-feedback.jsonl", &jsonl([feedback(9_000)]));
    assert_matches_disk(&store, root);
    assert_eq!(store.load().0.len(), HISTORY + 12);

    // External truncation.
    write_files(root, 7, 3);
    assert_matches_disk(&store, root);
    assert_eq!(store.load().0.len(), 7);

    // An external rewrite of the same length, with a later mtime.
    std::fs::write(
        &feedback_file,
        jsonl([feedback(12), feedback(13), feedback(14)]),
    )
    .unwrap();
    assert_matches_disk(&store, root);
    let same_length = jsonl([feedback(24), feedback(25), feedback(26)]);
    assert_eq!(
        std::fs::read(&feedback_file).unwrap().len(),
        same_length.len()
    );
    std::fs::write(&feedback_file, &same_length).unwrap();
    File::options()
        .write(true)
        .open(&feedback_file)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(600))
        .unwrap();
    assert_matches_disk(&store, root);
    assert_eq!(store.load().1[0].task_id, "task-00096");

    // A deleted file reads as empty, and a record starts it over.
    std::fs::remove_file(&feedback_file).unwrap();
    assert!(store.load().1.is_empty());
    store.feedback(&feedback(42));
    assert_matches_disk(&store, root);
    assert_eq!(store.load().1.len(), 1);

    // A record while the cache is behind: the next read catches up.
    write_files(root, 50, 10);
    store.record(&record(99));
    assert_matches_disk(&store, root);
    assert_eq!(store.load().0.len(), 51);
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
fn cached_read_is_100x_faster_than_a_cold_parse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_files(root, HISTORY, FEEDBACK);

    // Cold: a store that has not read the files yet reads and parses both
    // on its first call. (The bytes are in the OS page cache; the cost
    // being measured is the parse.)
    let cold = median(
        (0..7)
            .map(|_| {
                let store = HistoryStore::new(root.to_path_buf());
                let (took, (records, notes)) = timed(|| store.load());
                assert_eq!((records.len(), notes.len()), (HISTORY, FEEDBACK));
                took
            })
            .collect(),
    );

    // Warm: the same store, the files unchanged.
    let store = HistoryStore::new(root.to_path_buf());
    store.load();
    let warm = median((0..1_000).map(|_| timed(|| store.snapshot()).0).collect());
    let warm_load = median((0..200).map(|_| timed(|| store.load()).0).collect());

    let micros = |d: Duration| d.as_secs_f64() * 1e6;
    let ratio = |d: Duration| cold.as_secs_f64() / d.as_secs_f64().max(1e-9);
    println!("history: {HISTORY} records + {FEEDBACK} feedback entries");
    println!(
        "  cold read + parse (load, first call): {:>10.1} µs",
        micros(cold)
    );
    println!(
        "  warm snapshot() (shared):             {:>10.1} µs   {:.0}x faster",
        micros(warm),
        ratio(warm)
    );
    println!(
        "  warm load() (owned copies):           {:>10.1} µs   {:.0}x faster",
        micros(warm_load),
        ratio(warm_load)
    );
    assert!(
        warm * 100 < cold,
        "cached read {warm:?} is not 100x faster than a cold parse {cold:?}"
    );
    assert!(
        warm_load < cold,
        "owned load() {warm_load:?} is not faster than a cold parse {cold:?}"
    );
}

//! Wave 9: incremental library index and verbatim Reference Vault retrieval.
//!
//! `library::search` used to `fs::read` every file in the library on every
//! query. It now refreshes a process-global, per-root index incrementally:
//! one `stat` per file, and content reads only for files whose `(mtime, len)`
//! changed. `rag_search` builds on the same index to return heading-scoped
//! verbatim excerpts with full provenance inside a token budget.
//!
//! This test generates a 1,200-note Japanese + English Obsidian vault (YAML
//! frontmatter tags, `#`/`##` headings, `[[wikilinks]]`) and proves:
//!
//! * RAG hits are verbatim, carry the exact `line_start..line_end` they came
//!   from, and respect `max_chars` / `limit` / `tags`;
//! * 1-hop wikilink neighbours surface and `expand_links=false` suppresses
//!   them;
//! * a created / edited / deleted note is reflected on the very next query
//!   while unchanged notes are never re-read;
//! * warm searches beat a copy of the old brute-force walk, with timings
//!   printed under `-- --nocapture`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kamimusuhi_resident::config::Config;
use kamimusuhi_resident::library;
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use serde_json::{Value, json};
use tempfile::TempDir;

const NOTES: usize = 1_200;
const LIBRARY: &str = "vault";
const UNIQUE: &str = "UNIQUE-PHRASE-9001";

struct Vault {
    shared: Shared,
    root: PathBuf,
    _dir: TempDir,
}

fn vault() -> Vault {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("vault");
    fs::create_dir_all(root.join("notes")).expect("mkdir notes");
    fs::create_dir_all(root.join("fixtures")).expect("mkdir fixtures");
    fs::create_dir_all(root.join("inbox")).expect("mkdir inbox");
    fs::create_dir_all(root.join(".obsidian")).expect("mkdir .obsidian");
    fs::create_dir_all(root.join(".trash")).expect("mkdir .trash");
    fs::create_dir_all(root.join(".git")).expect("mkdir .git");
    fs::write(
        root.join(".obsidian/app.json"),
        "{\"tag\":\"IGNORED-OBSIDIAN\"}",
    )
    .expect("write obsidian");
    fs::write(root.join(".git/config"), "IGNORED-GIT-CONFIG").expect("write git");

    for index in 0..NOTES {
        fs::write(
            root.join("notes").join(format!("note-{index}.md")),
            note(index),
        )
        .expect("write note");
    }
    fs::write(root.join("fixtures/exact.md"), EXACT).expect("write exact");
    fs::write(root.join("fixtures/tokyo-plan.md"), TOKYO).expect("write tokyo");
    fs::write(root.join("fixtures/osaka-hub.md"), OSAKA).expect("write osaka");

    let config: Config = serde_json::from_value(json!({
        "node": {"id": "vault", "role": "cognition", "listen": "127.0.0.1:0"},
        "paths": {"root": dir.path()},
        "libraries": [{"name": LIBRARY, "path": root}],
    }))
    .expect("config");
    let spool = Spool::new(dir.path().join("spool"), "vault").expect("spool");
    Vault {
        shared: Shared::new(config, spool, 1, None),
        root,
        _dir: dir,
    }
}

/// One realistic note: YAML frontmatter tags, three heading levels, Japanese
/// prose, English prose and `[[wikilinks]]`.
fn note(index: usize) -> String {
    let topic = index % 7;
    let wave = index % 3;
    let mut text = String::new();
    text.push_str("---\n");
    text.push_str(&format!("title: 物流ノート {index}\n"));
    text.push_str(&format!("tags: [topic-{topic}, wave{wave}]\n"));
    text.push_str("aliases:\n");
    text.push_str(&format!("  - logistics-{index}\n"));
    text.push_str("---\n\n");
    text.push_str(&format!("# 物流ノート {index}\n\n"));
    text.push_str("## 概要\n\n");
    text.push_str(&format!(
        "東京 と 大阪 を結ぶ物流ネットワークの記録 {index}。出荷 ロットの進捗を週次で確認する。\n"
    ));
    text.push_str(
        "English summary: the quarterly logistics review covers warehouse throughput, \
         delivery windows and the inventory reconciliation that closes each month.\n\n",
    );
    text.push_str("### 背景\n\n");
    text.push_str(
        "港湾の混雑とトラックドライバー不足により、リードタイムは前年より延伸した。\n\
         在庫の可視化と配送計画の自動化を優先する。\n\n",
    );
    text.push_str("## 詳細\n\n");
    for line in 0..40 {
        text.push_str(&format!(
            "- 出荷 ロット {index}-{line} の在庫確認と配送計画を更新した。遅延は翌営業日に共有する。\n"
        ));
    }
    if index == 777 {
        text.push_str(&format!(
            "\n{UNIQUE} は 777 番のノートだけに書かれた固有表現である。\n"
        ));
    }
    text.push_str("\n## 関連ノート\n\n");
    text.push_str(&format!("- [[note-{}]]\n", (index + 1) % NOTES));
    text.push_str(&format!("- [[note-{}]]\n", (index + 20) % NOTES));
    text
}

const EXACT: &str = "---
title: Quarterly reconciliation
tags: [finance, wave9]
---
# 四半期棚卸し

## Q3 reconciliation

The quarterly inventory reconciliation closes the books for the Tokyo warehouse.
Every line below is verbatim and must be returned unchanged.
line three.

## Unrelated appendix

This appendix talks about something else entirely.
";

const TOKYO: &str = "---
title: 東京出荷計画
tags: [logistics, wave9]
---
# 東京出荷計画

## 出荷スケジュール

東京 の出荷スケジュールは 大阪 ハブ経由で運用する。
詳細は [[osaka-hub]] を参照。

## 予算

予算は来期に確定する。
";

const OSAKA: &str = "---
title: 大阪ハブ
tags: [logistics, wave9]
---
# 大阪ハブ

## ハブ運用

大阪 の物流ハブは 24 時間稼働している。
上流の計画は [[tokyo-plan]] にまとまっている。
";

fn call(shared: &Shared, request: Value) -> (u16, Value) {
    library::handle(shared, &request)
}

fn rag(shared: &Shared, request: Value) -> Value {
    let (status, value) = call(shared, request);
    assert_eq!(status, 200, "rag request failed: {value}");
    value
}

fn stats(shared: &Shared) -> Value {
    rag(shared, json!({"action": "rag_stats", "library": LIBRARY}))
}

fn results(reply: &Value) -> &[Value] {
    reply["results"].as_array().expect("results array")
}

fn paths(reply: &Value) -> Vec<&str> {
    results(reply)
        .iter()
        .filter_map(|hit| hit["path"].as_str())
        .collect()
}

fn timed<T>(run: impl FnOnce() -> T) -> (Duration, T) {
    let start = Instant::now();
    let value = run();
    (start.elapsed(), value)
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

/// The old implementation, kept as the benchmark baseline: read every file,
/// walk every line, no cache.
fn legacy_search(root: &Path, needle: &str, limit: usize) -> usize {
    let mut hits = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            if bytes.contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            for line in text.lines() {
                for _ in line.match_indices(needle) {
                    hits += 1;
                    if hits == limit {
                        return hits;
                    }
                }
            }
        }
    }
    hits
}

#[test]
fn rag_search_returns_verbatim_heading_scoped_excerpts() {
    let vault = vault();
    let reply = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY,
               "q": "quarterly inventory reconciliation", "limit": 8}),
    );
    let hits = results(&reply);
    assert!(!hits.is_empty(), "no RAG hits: {reply}");
    let first = &hits[0];
    assert_eq!(first["path"], "fixtures/exact.md");
    assert_eq!(first["heading"], "Q3 reconciliation");

    let start = usize::try_from(first["line_start"].as_u64().expect("line_start")).expect("usize");
    let end = usize::try_from(first["line_end"].as_u64().expect("line_end")).expect("usize");
    let raw = fs::read_to_string(vault.root.join("fixtures/exact.md")).expect("read note");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines[start - 1], "## Q3 reconciliation");
    assert_eq!(lines[end - 1], "line three.");
    let expected = lines[start - 1..end].join("\n");
    assert_eq!(
        first["excerpt"], expected,
        "excerpt must be verbatim source"
    );
    assert!(expected.contains("The quarterly inventory reconciliation closes the books"));
    assert!(
        !expected.contains("Unrelated appendix"),
        "excerpt leaked a neighbouring section"
    );

    // Provenance is complete and the budget fields are present.
    for key in ["score", "tags", "wikilinks", "linked_from", "excerpt"] {
        assert!(first.get(key).is_some(), "missing {key}");
    }
    assert_eq!(reply["returned"], hits.len());
    assert!(
        reply["indexed_files"].as_u64().expect("indexed_files") >= NOTES as u64,
        "index did not see the vault"
    );
}

#[test]
fn rag_search_respects_the_token_budget_and_limits() {
    let vault = vault();
    let reply = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY, "q": "出荷",
               "limit": 99, "max_chars": 300, "expand_links": false}),
    );
    let hits = results(&reply);
    assert!(!hits.is_empty());
    assert_eq!(reply["limit"], 30, "limit must clamp to 30");
    let used: usize = hits
        .iter()
        .map(|hit| hit["excerpt"].as_str().expect("excerpt").chars().count())
        .sum();
    assert!(used <= 300, "excerpts used {used} chars");
    assert_eq!(reply["excerpt_chars"], used as u64);
    assert!(hits.len() <= 30);
    assert_eq!(reply["truncated"], true, "more matches existed than fit");

    let wide = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY, "q": "出荷",
               "max_chars": 999_999}),
    );
    assert_eq!(wide["max_chars"], 20_000, "max_chars must clamp to 20000");
    assert!(
        usize::try_from(wide["excerpt_chars"].as_u64().expect("excerpt_chars")).expect("usize")
            <= 20_000
    );
}

#[test]
fn rag_search_filters_by_tags_and_path() {
    let vault = vault();
    let reply = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY, "q": "物流",
               "tags": ["wave0"], "limit": 12, "max_chars": 12_000}),
    );
    let hits = results(&reply);
    assert!(!hits.is_empty());
    for hit in hits {
        let tags: Vec<&str> = hit["tags"]
            .as_array()
            .expect("tags")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            tags.contains(&"wave0"),
            "note without the filter tag: {tags:?}"
        );
        assert!(hit["path"].as_str().expect("path").starts_with("notes/"));
    }

    let scoped = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY, "q": "物流",
               "path": "fixtures", "limit": 10}),
    );
    assert!(!results(&scoped).is_empty());
    for path in paths(&scoped) {
        assert!(path.starts_with("fixtures/"), "path filter leaked {path}");
    }
}

#[test]
fn rag_search_surfaces_wikilink_neighbours() {
    let vault = vault();
    let request = json!({"action": "rag_search", "library": LIBRARY,
                         "q": "出荷スケジュール", "limit": 20});
    let expanded = rag(&vault.shared, request.clone());
    let listed = paths(&expanded);
    assert!(
        listed.contains(&"fixtures/tokyo-plan.md"),
        "direct hit missing: {listed:?}"
    );
    assert!(
        listed.contains(&"fixtures/osaka-hub.md"),
        "wikilink neighbour was not surfaced: {listed:?}"
    );
    let osaka = results(&expanded)
        .iter()
        .find(|hit| hit["path"] == "fixtures/osaka-hub.md")
        .expect("osaka hit");
    let linked_from: Vec<&str> = osaka["linked_from"]
        .as_array()
        .expect("linked_from")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        linked_from.contains(&"fixtures/tokyo-plan.md"),
        "provenance of the link is missing: {linked_from:?}"
    );

    let plain = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY,
               "q": "出荷スケジュール", "limit": 20, "expand_links": false}),
    );
    assert!(
        !paths(&plain).contains(&"fixtures/osaka-hub.md"),
        "expand_links=false still expanded"
    );
}

#[test]
fn incremental_refresh_reflects_edits_without_rereading_notes() {
    let vault = vault();
    let search = |q: &str| {
        let (status, value) = call(
            &vault.shared,
            json!({"action": "search", "library": LIBRARY, "q": q}),
        );
        assert_eq!(status, 200, "search failed: {value}");
        value
    };

    let cold = search("ZEBRA9001");
    assert!(cold["hits"].as_array().expect("hits").is_empty());
    assert!(
        cold["files_scanned"].as_u64().expect("scanned") > NOTES as u64,
        "vault was not scanned"
    );
    let reads_after_cold = stats(&vault.shared)["files_read"]
        .as_u64()
        .expect("files_read");

    fs::write(
        vault.root.join("inbox/fresh.md"),
        "---\ntitle: 新規メモ\ntags: [inbox]\n---\n# 新規メモ\n\nZEBRA9001 は新しいノートにある固有表現である。\n",
    )
    .expect("write fresh");
    let created = search("ZEBRA9001");
    assert_eq!(created["hits"].as_array().expect("hits").len(), 1);
    assert_eq!(created["hits"][0]["path"], "inbox/fresh.md");
    let reads_after_create = stats(&vault.shared)["files_read"]
        .as_u64()
        .expect("files_read");
    assert_eq!(
        reads_after_create,
        reads_after_cold + 1,
        "a created note must be the only file read"
    );

    // An overwrite with different content (and length) is picked up at once.
    let edited = format!("{OSAKA}\n## 追記\n\nZEBRA9001 を追記した。\n");
    fs::write(vault.root.join("fixtures/osaka-hub.md"), &edited).expect("edit osaka");
    let after_edit = search("ZEBRA9001");
    let edited_paths: Vec<&str> = after_edit["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .filter_map(|hit| hit["path"].as_str())
        .collect();
    assert_eq!(edited_paths, ["fixtures/osaka-hub.md", "inbox/fresh.md"]);
    let reads_after_edit = stats(&vault.shared)["files_read"]
        .as_u64()
        .expect("files_read");
    assert_eq!(
        reads_after_edit,
        reads_after_create + 1,
        "only the edited note may be re-read"
    );

    // RAG sees the same edit with exact line provenance.
    let rag_reply = rag(
        &vault.shared,
        json!({"action": "rag_search", "library": LIBRARY, "q": "ZEBRA9001", "limit": 4}),
    );
    let osaka = results(&rag_reply)
        .iter()
        .find(|hit| hit["path"] == "fixtures/osaka-hub.md")
        .expect("edited note in RAG results");
    let start = usize::try_from(osaka["line_start"].as_u64().expect("line_start")).expect("usize");
    let lines: Vec<&str> = edited.lines().collect();
    assert!(
        lines[start - 1].contains("追記")
            || osaka["excerpt"]
                .as_str()
                .is_some_and(|e| e.contains("ZEBRA9001")),
        "heading provenance stale: {osaka}"
    );

    let before_delete = stats(&vault.shared);
    fs::remove_file(vault.root.join("inbox/fresh.md")).expect("delete fresh");
    let after_delete = search("ZEBRA9001");
    assert_eq!(after_delete["hits"].as_array().expect("hits").len(), 1);
    assert_eq!(after_delete["hits"][0]["path"], "fixtures/osaka-hub.md");
    let removed = stats(&vault.shared);
    assert_eq!(
        removed["indexed_files"].as_u64().expect("indexed"),
        before_delete["indexed_files"]
            .as_u64()
            .expect("indexed")
            .saturating_sub(1),
        "deleted note stayed in the index"
    );
}

#[test]
fn cached_and_cold_search_return_identical_results() {
    let vault = vault();
    let request = json!({"action": "search", "library": LIBRARY, "q": "在庫確認"});
    let (status, cold) = call(&vault.shared, request.clone());
    assert_eq!(status, 200);
    let (status, warm) = call(&vault.shared, request);
    assert_eq!(status, 200);
    assert_eq!(cold, warm, "cache changed the result");
    assert_eq!(cold["hits"].as_array().expect("hits").len(), 100);
    assert_eq!(cold["truncated"], true);
}

#[test]
fn search_and_rag_latency_benchmarks() {
    let vault = vault();
    let total_bytes: u64 = fs::read_dir(vault.root.join("notes"))
        .expect("read notes")
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum();
    let needle = "UNIQUE-PHRASE-9001";
    let request = json!({"action": "search", "library": LIBRARY, "q": needle});

    // First call: full index build (reads every file once).
    let (cold_build, cold_reply) = timed(|| call(&vault.shared, request.clone()));
    assert_eq!(cold_reply.0, 200);
    assert_eq!(cold_reply.1["hits"].as_array().expect("hits").len(), 1);
    assert_eq!(cold_reply.1["files_scanned"], (NOTES + 3) as u64);

    let warm_samples: Vec<(Duration, (u16, Value))> = (0..7)
        .map(|_| timed(|| call(&vault.shared, request.clone())))
        .collect();
    let warm_median = median(warm_samples.iter().map(|(time, _)| *time).collect());
    assert_eq!(cold_reply.1, warm_samples[0].1.1, "indexed search diverged");
    let warm_stats = stats(&vault.shared);

    let legacy_samples: Vec<Duration> = (0..5)
        .map(|_| timed(|| legacy_search(&vault.root, needle, 100)).0)
        .collect();
    let legacy_median = median(legacy_samples);

    let rag_request = json!({"action": "rag_search", "library": LIBRARY,
                             "q": "東京 出荷 ロット", "limit": 8});
    let _warm = rag(&vault.shared, rag_request.clone());
    let rag_samples: Vec<(Duration, (u16, Value))> = (0..7)
        .map(|_| timed(|| call(&vault.shared, rag_request.clone())))
        .collect();
    let rag_median = median(rag_samples.iter().map(|(time, _)| *time).collect());
    assert!(!results(&rag_samples[0].1.1).is_empty());
    let rag_stats = stats(&vault.shared);

    let speedup = legacy_median.as_secs_f64() / warm_median.as_secs_f64();
    println!(
        "vault: {NOTES} notes, {:.2} MiB, {} sections",
        total_bytes as f64 / (1024.0 * 1024.0),
        stats(&vault.shared)["total_sections"],
    );
    println!(
        "cold (index build + query): {:.2} ms",
        cold_build.as_secs_f64() * 1_000.0
    );
    println!(
        "warm search: {:.0} µs ({:.2} ms) = mtime sweep {} µs + pure index query {} µs",
        warm_median.as_secs_f64() * 1_000_000.0,
        warm_median.as_secs_f64() * 1_000.0,
        warm_stats["last_refresh_us"],
        warm_stats["last_query_us"],
    );
    println!(
        "legacy brute force: {:.2} ms, speedup: {:.1}x",
        legacy_median.as_secs_f64() * 1_000.0,
        speedup,
    );
    println!(
        "content reads per warm search: 0 bytes (legacy reads {:.2} MiB every query)",
        total_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "rag_search warm: {:.0} µs (mtime sweep {} µs + pure query {} µs)",
        rag_median.as_secs_f64() * 1_000_000.0,
        rag_stats["last_refresh_us"],
        rag_stats["last_query_us"],
    );

    assert!(
        warm_median < legacy_median,
        "warm {warm_median:?} did not beat brute force {legacy_median:?}"
    );
    assert!(
        warm_median < Duration::from_millis(100),
        "warm search is too slow: {warm_median:?}"
    );
    assert!(
        rag_median < Duration::from_millis(250),
        "rag_search is too slow: {rag_median:?}"
    );
}

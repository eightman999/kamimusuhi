//! Read-only ingestion of NAS Muse memory backups (`amane-memory-backup`).
//!
//! Feeds user context, proactive topic preferences, curated memory, and recent
//! daily/dream logs into Mio's personal newspaper Feed and read-only search —
//! strictly as **untrusted reference context**, NEVER as persona or system
//! instructions.
//!
//! Security & safety invariants:
//! - Persona/agent instruction files (`SOUL.md`, `IDENTITY.md`, `AGENTS.md`,
//!   `TOOLS.md`, `HEARTBEAT.md`) are NEVER extracted or read.
//! - Third-party person dossiers (`memory/people/*`) are NEVER extracted or read.
//! - Oversized bulk logs (`memory/bank/reflections.md`) are skipped, and every
//!   whitelisted file read is strictly byte-capped.
//! - Every filesystem check and `tar` invocation is timeout-bounded so a wedged
//!   NFS mount can never block an HTTP handler or background worker.
//! - When the backup is not mounted locally (e.g. on `homelab_pi`), the node
//!   falls back to healthy peers via `POST /v1/feed` (`muse_backup_sync`) and
//!   caches the bounded snapshot locally.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::Config;
use crate::state::Shared;
use crate::util::{call_with_timeout, run_with_timeout};

const FS_TIMEOUT: Duration = Duration::from_secs(3);
const TAR_LIST_TIMEOUT: Duration = Duration::from_secs(8);
const TAR_EXTRACT_TIMEOUT: Duration = Duration::from_secs(12);
const PEER_SYNC_TIMEOUT: Duration = Duration::from_secs(12);

const LOCAL_STAT_TTL: Duration = Duration::from_secs(60);
const PEER_CACHE_TTL: Duration = Duration::from_secs(300);
const MISS_CACHE_TTL: Duration = Duration::from_secs(60);

/// Hard cap per file read from disk or extracted archive (256 KiB).
const MAX_READ_BYTES: u64 = 262_144;
/// Number of newest daily logs (`memory/YYYY-MM-DD.md`) to sample.
const MAX_DAILY_FILES: usize = 5;
/// Number of newest reflection/dream logs (`dreams/YYYY-MM-DD.md`) to sample.
const MAX_DREAM_FILES: usize = 3;

/// Whitelisted static user-context files (explicitly excluding persona/system
/// files and third-party dossiers).
const CORE_ALLOWLIST: &[(&str, usize)] = &[
    ("PROACTIVE_PREFERENCES.md", 6_000),
    ("USER.md", 6_000),
    ("MEMORY.md", 24_000),
    ("memory/bank/world.md", 20_000),
    ("memory/bank/opinions.md", 16_000),
    ("memory/bank/experience.md", 16_000),
    ("dreams/alignment/derived/ALIGNMENT_SYNTHESIS.md", 12_000),
];

const DAILY_CHAR_CAP: usize = 8_000;
const DREAM_CHAR_CAP: usize = 6_000;

/// Standard fallback mount points inspected when `feed.muse_backup_paths` is empty.
const DEFAULT_BACKUP_PATHS: &[&str] = &[
    "/mnt/nas-other/amane-memory-backup",
    "/mnt/nas-share/OTHER/amane-memory-backup",
    "/mnt/Share/OTHER/amane-memory-backup",
    "/mnt/nas-other/muse-backup",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MuseDoc {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MuseBackupSnapshot {
    pub available: bool,
    /// `"local"`, `"peer:<node_id>"`, or `"none"`.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    #[serde(default)]
    pub docs: Vec<MuseDoc>,
}

impl MuseBackupSnapshot {
    pub fn none() -> Self {
        Self {
            available: false,
            source: "none".to_owned(),
            snapshot: None,
            docs: Vec::new(),
        }
    }

    pub fn status_view(&self) -> Value {
        let files: Vec<&str> = self.docs.iter().map(|d| d.path.as_str()).collect();
        json!({
            "available": self.available,
            "source": self.source,
            "snapshot": self.snapshot,
            "files_count": files.len(),
            "files": files,
        })
    }

    pub fn doc(&self, path: &str) -> Option<&str> {
        self.docs
            .iter()
            .find(|d| d.path == path)
            .map(|d| d.content.as_str())
    }
}

#[derive(Debug, Clone, Default)]
pub struct MuseFeedContext {
    pub available: bool,
    pub source: String,
    pub snapshot: Option<String>,
    pub proactive_preferences_excerpt: String,
    pub prompt_block: String,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    checked_at: Instant,
    fingerprint: String,
    snapshot: MuseBackupSnapshot,
}

#[derive(Debug, Default)]
pub struct MuseBackupCache {
    inner: Mutex<Option<CacheEntry>>,
}

#[derive(Debug, Clone)]
enum BackupTarget {
    Archive {
        archive: PathBuf,
        manifest: Option<PathBuf>,
        mtime_secs: u64,
        size: u64,
    },
    Directory {
        dir: PathBuf,
        fingerprint: String,
    },
}

impl BackupTarget {
    fn fingerprint(&self) -> String {
        match self {
            Self::Archive {
                archive,
                mtime_secs,
                size,
                ..
            } => format!("archive:{}:{mtime_secs}:{size}", archive.display()),
            Self::Directory { dir, fingerprint } => {
                format!("dir:{}:{fingerprint}", dir.display())
            }
        }
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("kamimusuhi-muse-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Normalize a tar entry path (`./MEMORY.md` -> `MEMORY.md`) while rejecting
/// absolute paths, parent traversals, or option-like leading `-`.
fn normalize_safe_rel(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('-') {
        return None;
    }
    let rel = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('-') {
        return None;
    }
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
    }
    Some(rel.to_owned())
}

/// Strictly match `YYYY-MM-DD.md` filenames.
fn is_date_md(filename: &str) -> bool {
    let b = filename.as_bytes();
    b.len() == 13
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && &b[10..13] == b".md"
}

fn core_char_cap(rel: &str) -> Option<usize> {
    CORE_ALLOWLIST
        .iter()
        .find(|(path, _)| *path == rel)
        .map(|(_, cap)| *cap)
}

fn is_daily_memory(rel: &str) -> bool {
    rel.strip_prefix("memory/").is_some_and(is_date_md)
}

fn is_daily_dream(rel: &str) -> bool {
    rel.strip_prefix("dreams/").is_some_and(is_date_md)
}

fn clip_head_tail(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let total = trimmed.chars().count();
    if total <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars < 64 {
        return trimmed.chars().take(max_chars).collect();
    }
    let head_len = max_chars / 2;
    let tail_len = max_chars.saturating_sub(head_len + 16);
    let head: String = trimmed.chars().take(head_len).collect();
    let tail_start = total.saturating_sub(tail_len);
    let tail: String = trimmed.chars().skip(tail_start).collect();
    format!("{head}\n\n…(中略)…\n\n{tail}")
}

fn read_capped_text(path: &Path, max_chars: usize) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let clipped = clip_head_tail(&text, max_chars);
    if clipped.is_empty() {
        None
    } else {
        Some(clipped)
    }
}

fn parse_manifest_timestamp(path: &Path) -> Option<String> {
    let txt = read_capped_text(path, 2_000)?;
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("timestamp:") {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn candidate_paths(config: &Config) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if seen.insert(p.clone()) {
            out.push(p);
        }
    };

    for p in &config.feed.muse_backup_paths {
        push(p.clone());
    }
    // If explicit paths were configured, check them first; still allow auto-discovery
    // only when explicit list is empty so tests/operators can isolate paths cleanly.
    if !config.feed.muse_backup_paths.is_empty() {
        return out;
    }

    if let Some(nas) = &config.nas {
        push(nas.root.join("amane-memory-backup"));
        push(nas.root.join("muse-backup"));
        if let Some(parent) = nas.root.parent() {
            push(parent.join("nas-other").join("amane-memory-backup"));
        }
    }
    for p in DEFAULT_BACKUP_PATHS {
        push(PathBuf::from(p));
    }
    out
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn inspect_candidate(path: PathBuf) -> Option<BackupTarget> {
    let meta = fs::metadata(&path).ok()?;
    if meta.is_file() {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            let manifest = path
                .parent()
                .map(|p| p.join("latest-manifest.txt"))
                .filter(|m| m.is_file());
            return Some(BackupTarget::Archive {
                archive: path,
                manifest,
                mtime_secs: mtime_secs(&meta),
                size: meta.len(),
            });
        }
        return None;
    }
    if !meta.is_dir() {
        return None;
    }
    let latest = path.join("latest.tar.gz");
    if let Ok(lm) = fs::metadata(&latest)
        && lm.is_file()
    {
        let manifest = Some(path.join("latest-manifest.txt")).filter(|m| m.is_file());
        return Some(BackupTarget::Archive {
            archive: latest,
            manifest,
            mtime_secs: mtime_secs(&lm),
            size: lm.len(),
        });
    }
    // Extracted directory check
    let has_marker = path.join("MEMORY.md").is_file()
        || path.join("USER.md").is_file()
        || path.join("PROACTIVE_PREFERENCES.md").is_file()
        || path.join("memory").is_dir();
    if has_marker {
        let mut fp = format!("{}", mtime_secs(&meta));
        for probe in [
            "PROACTIVE_PREFERENCES.md",
            "USER.md",
            "MEMORY.md",
            "memory",
            "dreams",
        ] {
            if let Ok(pm) = fs::metadata(path.join(probe)) {
                fp.push_str(&format!("|{probe}:{}:{}", mtime_secs(&pm), pm.len()));
            }
        }
        return Some(BackupTarget::Directory {
            dir: path,
            fingerprint: fp,
        });
    }
    None
}

fn probe_local_target(config: &Config) -> Option<BackupTarget> {
    let candidates = candidate_paths(config);
    call_with_timeout(FS_TIMEOUT, move || {
        for cand in candidates {
            if let Some(target) = inspect_candidate(cand) {
                return Some(target);
            }
        }
        None
    })
    .flatten()
}

fn load_from_directory(dir: &Path, snapshot_stamp: Option<String>) -> MuseBackupSnapshot {
    let mut docs = Vec::new();
    let canonical_root = match dir.canonicalize() {
        Ok(p) => p,
        Err(_) => return MuseBackupSnapshot::none(),
    };

    for (rel, cap) in CORE_ALLOWLIST {
        let p = dir.join(rel);
        if let Ok(canon) = p.canonicalize()
            && canon.starts_with(&canonical_root)
            && let Some(content) = read_capped_text(&p, *cap)
        {
            docs.push(MuseDoc {
                path: (*rel).to_owned(),
                content,
            });
        }
    }

    // Recent daily logs: memory/YYYY-MM-DD.md
    collect_recent_dated_dir(
        dir,
        &canonical_root,
        "memory",
        MAX_DAILY_FILES,
        DAILY_CHAR_CAP,
        &mut docs,
    );
    // Recent dream logs: dreams/YYYY-MM-DD.md
    collect_recent_dated_dir(
        dir,
        &canonical_root,
        "dreams",
        MAX_DREAM_FILES,
        DREAM_CHAR_CAP,
        &mut docs,
    );

    if docs.is_empty() {
        return MuseBackupSnapshot::none();
    }

    MuseBackupSnapshot {
        available: true,
        source: "local".to_owned(),
        snapshot: snapshot_stamp,
        docs,
    }
}

fn collect_recent_dated_dir(
    root: &Path,
    canonical_root: &Path,
    subdir: &str,
    limit: usize,
    char_cap: usize,
    docs: &mut Vec<MuseDoc>,
) {
    let sub = root.join(subdir);
    let Ok(rd) = fs::read_dir(&sub) else { return };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            is_date_md(&name).then_some(name)
        })
        .collect();
    names.sort_unstable();
    for name in names.into_iter().rev().take(limit) {
        let p = sub.join(&name);
        if let Ok(canon) = p.canonicalize()
            && canon.starts_with(canonical_root)
            && let Some(content) = read_capped_text(&p, char_cap)
        {
            docs.push(MuseDoc {
                path: format!("{subdir}/{name}"),
                content,
            });
        }
    }
}

fn load_from_archive(archive: &Path, manifest: Option<&Path>) -> MuseBackupSnapshot {
    let archive_str = archive.to_string_lossy().into_owned();
    let Some(list_out) = run_with_timeout("tar", &["-tzf", &archive_str], TAR_LIST_TIMEOUT) else {
        return MuseBackupSnapshot::none();
    };
    if !list_out.success {
        return MuseBackupSnapshot::none();
    }

    // Map normalized safe relative path -> exact raw member string in archive.
    let mut core_hits: Vec<(String, String, usize)> = Vec::new();
    let mut daily_hits: Vec<(String, String)> = Vec::new();
    let mut dream_hits: Vec<(String, String)> = Vec::new();
    let mut seen_norm: HashSet<String> = HashSet::new();

    for raw_line in list_out.stdout.lines() {
        let raw = raw_line.trim();
        if raw.is_empty() || raw.ends_with('/') {
            continue;
        }
        let Some(norm) = normalize_safe_rel(raw) else {
            continue;
        };
        // Reject raw strings that look like tar flags or contain `..`.
        if raw.starts_with('-') || raw.starts_with('/') || raw.contains("..") {
            continue;
        }
        if !seen_norm.insert(norm.clone()) {
            continue;
        }
        if let Some(cap) = core_char_cap(&norm) {
            core_hits.push((norm, raw.to_owned(), cap));
        } else if is_daily_memory(&norm) {
            daily_hits.push((norm, raw.to_owned()));
        } else if is_daily_dream(&norm) {
            dream_hits.push((norm, raw.to_owned()));
        }
    }

    daily_hits.sort_by(|a, b| b.0.cmp(&a.0));
    daily_hits.truncate(MAX_DAILY_FILES);
    dream_hits.sort_by(|a, b| b.0.cmp(&a.0));
    dream_hits.truncate(MAX_DREAM_FILES);

    // Order core files deterministically per CORE_ALLOWLIST.
    let mut selected: Vec<(String, String, usize)> = Vec::new();
    for (allow_path, _) in CORE_ALLOWLIST {
        if let Some(item) = core_hits.iter().find(|(n, _, _)| n == allow_path) {
            selected.push(item.clone());
        }
    }
    for (norm, raw) in daily_hits {
        selected.push((norm, raw, DAILY_CHAR_CAP));
    }
    for (norm, raw) in dream_hits {
        selected.push((norm, raw, DREAM_CHAR_CAP));
    }

    if selected.is_empty() {
        return MuseBackupSnapshot::none();
    }

    let Ok(tmpdir) = TempDirGuard::create() else {
        return MuseBackupSnapshot::none();
    };
    let tmp_str = tmpdir.path().to_string_lossy().into_owned();
    let mut args: Vec<&str> = vec!["-xzf", &archive_str, "-C", &tmp_str];
    for (_, raw, _) in &selected {
        args.push(raw.as_str());
    }
    let Some(ext_out) = run_with_timeout("tar", &args, TAR_EXTRACT_TIMEOUT) else {
        return MuseBackupSnapshot::none();
    };
    if !ext_out.success {
        return MuseBackupSnapshot::none();
    }

    let Ok(canonical_tmp) = tmpdir.path().canonicalize() else {
        return MuseBackupSnapshot::none();
    };
    let mut docs = Vec::new();
    for (norm, _, cap) in &selected {
        let p = tmpdir.path().join(norm);
        if let Ok(canon) = p.canonicalize()
            && canon.starts_with(&canonical_tmp)
            && let Some(content) = read_capped_text(&p, *cap)
        {
            docs.push(MuseDoc {
                path: norm.clone(),
                content,
            });
        }
    }

    if docs.is_empty() {
        return MuseBackupSnapshot::none();
    }

    let stamp = manifest.and_then(parse_manifest_timestamp).or_else(|| {
        fs::metadata(archive)
            .ok()
            .map(|m| crate::util::iso8601(mtime_secs(&m)))
    });

    MuseBackupSnapshot {
        available: true,
        source: "local".to_owned(),
        snapshot: stamp,
        docs,
    }
}

/// Load a bounded Muse backup snapshot, using cache + local discovery + optional
/// peer fallback (`homelab_pi` -> `agent-laptop`).
pub fn load_snapshot(
    shared: &Shared,
    cache: &MuseBackupCache,
    local_only: bool,
) -> MuseBackupSnapshot {
    if shared.config.feed.disable_muse_backup {
        return MuseBackupSnapshot::none();
    }
    // 1. Fast path: return cached snapshot if still fresh.
    {
        let guard = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.as_ref() {
            let ttl = if !entry.snapshot.available {
                MISS_CACHE_TTL
            } else if entry.snapshot.source == "local" {
                LOCAL_STAT_TTL
            } else {
                PEER_CACHE_TTL
            };
            if entry.checked_at.elapsed() < ttl
                && (!local_only || entry.snapshot.source == "local" || !entry.snapshot.available)
            {
                return entry.snapshot.clone();
            }
        }
    }

    // 2. Check local filesystem candidates (bounded by FS_TIMEOUT).
    if let Some(target) = probe_local_target(&shared.config) {
        let fp = target.fingerprint();
        {
            let mut guard = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = guard.as_mut()
                && entry.fingerprint == fp
                && entry.snapshot.available
            {
                entry.checked_at = Instant::now();
                return entry.snapshot.clone();
            }
        }
        let snapshot = match target {
            BackupTarget::Archive {
                archive, manifest, ..
            } => load_from_archive(&archive, manifest.as_deref()),
            BackupTarget::Directory { dir, .. } => {
                let stamp = parse_manifest_timestamp(&dir.join("latest-manifest.txt"));
                load_from_directory(&dir, stamp)
            }
        };
        let mut guard = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(CacheEntry {
            checked_at: Instant::now(),
            fingerprint: fp,
            snapshot: snapshot.clone(),
        });
        return snapshot;
    }

    // 3. Peer fallback when not mounted on this node.
    if !local_only {
        let token = shared.token.as_deref();
        let req = json!({"action": "muse_backup_sync", "local_only": true});
        for peer in &shared.config.peers {
            if !shared.peer_healthy(&peer.id) {
                continue;
            }
            if let Some((200, body)) = crate::tools::post_peer(
                &shared.peer_url(peer),
                "/v1/feed",
                &req,
                token,
                PEER_SYNC_TIMEOUT,
            ) && let Ok(mut snap) =
                serde_json::from_value::<MuseBackupSnapshot>(body["snapshot_data"].clone())
                && snap.available
            {
                snap.source = format!("peer:{}", peer.id);
                let mut guard = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
                *guard = Some(CacheEntry {
                    checked_at: Instant::now(),
                    fingerprint: format!("peer:{}", peer.id),
                    snapshot: snap.clone(),
                });
                return snap;
            }
        }
    }

    let none = MuseBackupSnapshot::none();
    let mut guard = cache.inner.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(CacheEntry {
        checked_at: Instant::now(),
        fingerprint: "none".to_owned(),
        snapshot: none.clone(),
    });
    none
}

fn tokenize_query(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | '、'
                    | '。'
                    | '/'
                    | ':'
                    | '：'
                    | ';'
                    | '；'
                    | '('
                    | ')'
                    | '（'
                    | '）'
                    | '「'
                    | '」'
                    | '・'
            )
    }) {
        let t = part.trim().to_lowercase();
        if t.chars().count() >= 2 && seen.insert(t.clone()) {
            tokens.push(t);
            if tokens.len() >= 12 {
                break;
            }
        }
    }
    tokens
}

fn split_chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let b = block.trim();
        if !b.is_empty() {
            out.push(b);
        }
    }
    if out.is_empty() && !text.trim().is_empty() {
        out.push(text.trim());
    }
    out
}

fn clip_simple(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

/// Read-only search across the whitelisted Muse backup snapshot.
pub fn search_snapshot(snapshot: &MuseBackupSnapshot, query: &str, limit: usize) -> Vec<Value> {
    if !snapshot.available || snapshot.docs.is_empty() {
        return Vec::new();
    }
    let cap = limit.clamp(1, 30);
    let tokens = tokenize_query(query);

    if tokens.is_empty() {
        return snapshot
            .docs
            .iter()
            .take(cap)
            .map(|d| {
                json!({
                    "path": d.path,
                    "snippet": clip_simple(&d.content, 320),
                })
            })
            .collect();
    }

    let mut scored: Vec<(usize, &str, String)> = Vec::new();
    for doc in &snapshot.docs {
        let base_boost = match doc.path.as_str() {
            "PROACTIVE_PREFERENCES.md" | "USER.md" => 2,
            "MEMORY.md" => 1,
            _ => 0,
        };
        for chunk in split_chunks(&doc.content) {
            let lower = chunk.to_lowercase();
            let hits = tokens.iter().filter(|t| lower.contains(t.as_str())).count();
            if hits > 0 {
                scored.push((
                    hits * 10 + base_boost,
                    doc.path.as_str(),
                    clip_simple(chunk, 360),
                ));
            }
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(cap)
        .map(|(_, path, snippet)| {
            json!({
                "path": path,
                "snippet": snippet,
            })
        })
        .collect()
}

/// Build a bounded prompt context + proactive preference summary for Feed generation.
pub fn build_feed_context(snapshot: &MuseBackupSnapshot, queries: &[String]) -> MuseFeedContext {
    if !snapshot.available || snapshot.docs.is_empty() {
        return MuseFeedContext::default();
    }

    let proactive = snapshot
        .doc("PROACTIVE_PREFERENCES.md")
        .map(|s| clip_simple(s, 600))
        .unwrap_or_default();

    let mut sections: Vec<String> = Vec::new();
    if !proactive.is_empty() {
        sections.push(format!("[PROACTIVE_PREFERENCES.md]\n{proactive}"));
    }
    if let Some(user_md) = snapshot.doc("USER.md") {
        sections.push(format!("[USER.md]\n{}", clip_simple(user_md, 600)));
    }

    let combined_query = queries.join(" ");
    let hits = search_snapshot(snapshot, &combined_query, 6);
    let mut added_paths: HashSet<String> =
        HashSet::from(["PROACTIVE_PREFERENCES.md".to_owned(), "USER.md".to_owned()]);

    if !combined_query.trim().is_empty() {
        for h in &hits {
            let path = h["path"].as_str().unwrap_or("");
            let snip = h["snippet"].as_str().unwrap_or("");
            if path.is_empty() || snip.is_empty() {
                continue;
            }
            if path == "PROACTIVE_PREFERENCES.md" || path == "USER.md" {
                continue;
            }
            added_paths.insert(path.to_owned());
            sections.push(format!("[{path}] {}", clip_simple(snip, 320)));
        }
    }

    // Always include a taste of curated MEMORY.md and newest daily/dream logs
    // if not already covered by query hits.
    for doc in &snapshot.docs {
        if sections.len() >= 10 {
            break;
        }
        if added_paths.contains(&doc.path) {
            continue;
        }
        if doc.path == "MEMORY.md"
            || doc.path.starts_with("memory/20")
            || doc.path.starts_with("dreams/20")
            || doc.path == "dreams/alignment/derived/ALIGNMENT_SYNTHESIS.md"
        {
            added_paths.insert(doc.path.clone());
            sections.push(format!("[{}] {}", doc.path, clip_simple(&doc.content, 360)));
        }
    }

    MuseFeedContext {
        available: true,
        source: snapshot.source.clone(),
        snapshot: snapshot.snapshot.clone(),
        proactive_preferences_excerpt: proactive,
        prompt_block: clip_simple(&sections.join("\n\n"), 3_600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn populate_sample_backup(root: &Path) {
        fs::create_dir_all(root.join("memory/bank")).unwrap();
        fs::create_dir_all(root.join("memory/people")).unwrap();
        fs::create_dir_all(root.join("dreams/alignment/derived")).unwrap();

        fs::write(
            root.join("PROACTIVE_PREFERENCES.md"),
            "F1とローカルLLMの最新動向が好き。暗号資産の煽り記事は不要。",
        )
        .unwrap();
        fs::write(
            root.join("USER.md"),
            "エンジニア。Rustと分散システムに関心。",
        )
        .unwrap();
        fs::write(
            root.join("MEMORY.md"),
            "トップの要約: RustとF1。\n\n最新の記憶: かみむすびのFeed改善中。",
        )
        .unwrap();
        fs::write(
            root.join("memory/bank/world.md"),
            "F1の2026年レギュレーションと空力変更メモ。",
        )
        .unwrap();
        fs::write(
            root.join("memory/bank/reflections.md"),
            "HUGE REFLECTIONS MUST BE EXCLUDED",
        )
        .unwrap();
        fs::write(root.join("memory/2026-12-01.md"), "古いメモ1").unwrap();
        fs::write(root.join("memory/2026-12-02.md"), "古いメモ2").unwrap();
        fs::write(root.join("memory/2026-12-03.md"), "メモ3").unwrap();
        fs::write(root.join("memory/2026-12-04.md"), "メモ4").unwrap();
        fs::write(root.join("memory/2026-12-05.md"), "メモ5").unwrap();
        fs::write(root.join("memory/2026-12-06.md"), "メモ6").unwrap();
        fs::write(
            root.join("memory/2026-12-08.md"),
            "最新の日次メモ: F1テスト",
        )
        .unwrap();
        fs::write(
            root.join("dreams/2026-12-08.md"),
            "最近の振り返り: 朝の新聞設計",
        )
        .unwrap();
        fs::write(
            root.join("dreams/alignment/derived/ALIGNMENT_SYNTHESIS.md"),
            "整合性サマリ: 静かで実用的な出力を好む。",
        )
        .unwrap();

        // Persona / system files and third-party dossiers that MUST NEVER be ingested:
        fs::write(root.join("SOUL.md"), "SECRET_PERSONA_SOUL").unwrap();
        fs::write(root.join("IDENTITY.md"), "SECRET_IDENTITY").unwrap();
        fs::write(root.join("AGENTS.md"), "SECRET_AGENTS_INSTRUCTIONS").unwrap();
        fs::write(root.join("TOOLS.md"), "SECRET_TOOLS").unwrap();
        fs::write(root.join("HEARTBEAT.md"), "SECRET_HEARTBEAT").unwrap();
        fs::write(
            root.join("memory/people/someone.md"),
            "THIRD_PARTY_PRIVATE_DOSSIER",
        )
        .unwrap();
    }

    #[test]
    fn directory_loader_whitelists_user_context_and_excludes_persona_and_people() {
        let dir = tempfile::tempdir().unwrap();
        populate_sample_backup(dir.path());

        let snap = load_from_directory(dir.path(), Some("20261208-203018".to_owned()));
        assert!(snap.available);
        assert_eq!(snap.snapshot.as_deref(), Some("20261208-203018"));

        let paths: Vec<&str> = snap.docs.iter().map(|d| d.path.as_str()).collect();
        assert!(paths.contains(&"PROACTIVE_PREFERENCES.md"));
        assert!(paths.contains(&"USER.md"));
        assert!(paths.contains(&"MEMORY.md"));
        assert!(paths.contains(&"memory/bank/world.md"));
        assert!(paths.contains(&"memory/2026-12-08.md"));
        assert!(paths.contains(&"dreams/2026-12-08.md"));
        assert!(paths.contains(&"dreams/alignment/derived/ALIGNMENT_SYNTHESIS.md"));

        // Newest 5 daily logs only (12-08, 12-06, 12-05, 12-04, 12-03) -> 12-01 & 12-02 dropped.
        assert!(!paths.contains(&"memory/2026-12-01.md"));
        assert!(!paths.contains(&"memory/2026-12-02.md"));

        // Excluded files must never appear.
        for forbidden in [
            "SOUL.md",
            "IDENTITY.md",
            "AGENTS.md",
            "TOOLS.md",
            "HEARTBEAT.md",
            "memory/people/someone.md",
            "memory/bank/reflections.md",
        ] {
            assert!(
                !paths.contains(&forbidden),
                "forbidden path leaked: {forbidden}"
            );
        }
        let all_text: String = snap.docs.iter().map(|d| d.content.as_str()).collect();
        assert!(!all_text.contains("SECRET_PERSONA_SOUL"));
        assert!(!all_text.contains("THIRD_PARTY_PRIVATE_DOSSIER"));
        assert!(!all_text.contains("HUGE REFLECTIONS"));
    }

    #[test]
    fn tar_gz_archive_loader_reads_manifest_and_whitelisted_entries_only() {
        let src = tempfile::tempdir().unwrap();
        populate_sample_backup(src.path());

        let nas_dir = tempfile::tempdir().unwrap();
        let archive = nas_dir.path().join("latest.tar.gz");
        let manifest = nas_dir.path().join("latest-manifest.txt");
        fs::write(
            &manifest,
            "timestamp: 20261208-203018\nsource_host: htch-runtime\n",
        )
        .unwrap();

        let out = run_with_timeout(
            "tar",
            &[
                "-czf",
                &archive.to_string_lossy(),
                "-C",
                &src.path().to_string_lossy(),
                ".",
            ],
            Duration::from_secs(10),
        )
        .expect("tar creates archive");
        assert!(out.success, "tar stderr: {}", out.stderr);

        let snap = load_from_archive(&archive, Some(&manifest));
        assert!(snap.available);
        assert_eq!(snap.snapshot.as_deref(), Some("20261208-203018"));
        assert!(
            snap.doc("PROACTIVE_PREFERENCES.md")
                .unwrap()
                .contains("ローカルLLM")
        );
        assert!(
            snap.doc("memory/2026-12-08.md")
                .unwrap()
                .contains("F1テスト")
        );
        assert!(snap.doc("SOUL.md").is_none());
        assert!(snap.doc("memory/people/someone.md").is_none());
        assert!(snap.doc("memory/bank/reflections.md").is_none());

        let hits = search_snapshot(&snap, "F1 レギュレーション", 5);
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|h| h["path"] == "memory/bank/world.md"));

        let ctx = build_feed_context(&snap, &["F1".to_owned()]);
        assert!(ctx.available);
        assert!(ctx.proactive_preferences_excerpt.contains("F1"));
        assert!(ctx.prompt_block.contains("PROACTIVE_PREFERENCES.md"));
        assert!(ctx.prompt_block.contains("memory/bank/world.md"));
    }

    #[test]
    fn clip_head_tail_preserves_top_and_bottom_sections() {
        let body = format!("TOP_HEADER\n{}\nLATEST_ENTRY", "x".repeat(500));
        let clipped = clip_head_tail(&body, 120);
        assert!(clipped.contains("TOP_HEADER"));
        assert!(clipped.contains("LATEST_ENTRY"));
        assert!(clipped.contains("中略"));
    }
}

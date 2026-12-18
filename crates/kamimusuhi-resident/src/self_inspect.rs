//! Self-inspection, bounded self-modification, and durable service restart tool
//! enabled when `tools.access_mode == "full"`.
//!
//! Allows the individual (and never delegated external agents — `self_inspect`
//! is `IdentityProtected`) to inspect and edit its own runtime configuration
//! (`resident.json`, `agent-executors.json`, `runtime.json`), workspace source
//! files, `current_state/`, logs, and mounted NAS storage, plus trigger durable
//! service restarts via `service_control` — while strictly refusing secret/
//! credential files, canonical SQLite overwrites, path traversal, and invalid
//! `resident.json` configs.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use kamimusuhi_core::digest::content_digest;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::config::{AccessMode, Config};
use crate::state::Shared;

const DEFAULT_READ_BYTES: usize = 16 * 1024;
const MAX_READ_BYTES: usize = 64 * 1024;
const DEFAULT_READ_LINES: usize = 200;
const MAX_READ_LINES: usize = 1_000;
const MAX_WRITE_BYTES: usize = 512 * 1024;
const DEFAULT_TAIL_LINES: usize = 40;
const MAX_TAIL_LINES: usize = 200;
const MAX_LIST_ENTRIES: usize = 200;
const DEFAULT_SEARCH_HITS: usize = 15;
const MAX_SEARCH_HITS: usize = 30;
const MAX_SEARCH_FILES: usize = 2_000;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_DB_ROWS: usize = 40;
const MAX_DB_ROWS: usize = 100;

pub fn definitions() -> Vec<Value> {
    vec![json!({
        "type": "function",
        "function": {
            "name": "self_inspect",
            "description": "Inspect, edit, accept identity, and restart this Kamimusuhi node (only when tools.access_mode is full). Read/audit config (resident.json, agent-executors.json, runtime.json), workspace source code, skills, research, current_state, individual files, logs, mounted NAS, host_metrics, and read-only SQLite; write/edit/delete non-secret text files with pre-write validation (resident.json/runtime.json/agent-executors.json) and automatic staging for in-turn runtime.json edits; inspect/accept identity digests (identity_status/identity_accept); and trigger turn-draining service restarts via restart/restart_status.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "overview",
                            "host_metrics",
                            "list",
                            "read",
                            "tail",
                            "search",
                            "db_tables",
                            "db_query",
                            "write",
                            "edit",
                            "delete",
                            "identity_status",
                            "identity_accept",
                            "restart",
                            "restart_status"
                        ],
                        "description": "overview: roots/services; host_metrics: CPU/RAM/disk/tooling; list/read/tail/search: inspect files (read supports start_line/max_lines or byte offset); db_tables/db_query: read-only SQLite; write/edit/delete: validated file mutations (runtime.json auto-stages until turn end); identity_status/identity_accept: check or accept identity digest without flock deadlock; restart/restart_status: turn-draining service restart (default service='resident', accept_identity=true)"
                    },
                    "root": {
                        "type": "string",
                        "enum": ["node_root", "config", "individual", "current_state", "logs", "nas", "workspace", "skills", "research"],
                        "description": "Named root to inspect or modify (optional when path is an absolute path inside one of these roots)"
                    },
                    "path": {
                        "type": "string",
                        "description": "Relative path within root, or an absolute path inside an allowed self root (e.g. /srv/kamimusuhi/config/resident.json)"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset for read (ignored when start_line is specified)"
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based start line for UTF-8 line-numbered read (recommended for source code)"
                    },
                    "max_lines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 1000,
                        "description": "Max lines to return when start_line is specified (default 200, max 1000)"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 65536,
                        "description": "Max bytes for byte-mode read (default 16384, max 65536), max lines for tail (default 40, max 200), max hits for search (default 15, max 30), or max rows for db_query (default 40, max 100)"
                    },
                    "q": {
                        "type": "string",
                        "minLength": 2,
                        "description": "Substring query for search"
                    },
                    "sql": {
                        "type": "string",
                        "minLength": 6,
                        "description": "Single read-only SELECT/WITH/PRAGMA/EXPLAIN statement for db_query"
                    },
                    "content": {
                        "type": "string",
                        "description": "Full UTF-8 file content for action='write' (max 512 KiB)"
                    },
                    "target": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Exact substring to replace for action='edit'"
                    },
                    "replacement": {
                        "type": "string",
                        "description": "Replacement text for action='edit'"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "default": false,
                        "description": "Replace every occurrence of target for action='edit' (default false: requires unique match)"
                    },
                    "create_dirs": {
                        "type": "boolean",
                        "default": true,
                        "description": "Create missing parent directories for action='write' (default true)"
                    },
                    "backup": {
                        "type": "boolean",
                        "default": true,
                        "description": "Save a timestamped backup before overwriting (stored under node_root/backups/self-inspect for workspace files so git stays clean; default true)"
                    },
                    "accept_identity": {
                        "type": "boolean",
                        "default": true,
                        "description": "Auto-accept updated identity declaration after turn end or on resident reboot (default true for runtime.json edits and resident restarts)"
                    },
                    "reason": {
                        "type": "string",
                        "description": "Short audit reason for action='identity_accept' or 'restart'"
                    },
                    "service": {
                        "type": "string",
                        "description": "Configured service name for action='restart' (defaults to 'resident')"
                    },
                    "delay_secs": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 60,
                        "description": "Optional post-drain delay in seconds before action='restart' executes"
                    },
                    "request_id": {
                        "type": "string",
                        "pattern": "^[a-f0-9]{32}$",
                        "description": "32-hex restart ticket ID for action='restart_status' (or idempotency key for action='restart')"
                    }
                },
                "required": ["action"]
            }
        }
    })]
}

pub fn call(shared: &Shared, args: &Value) -> (u16, Value) {
    if shared.config.tools.access_mode != AccessMode::Full {
        return fail("self_inspect requires tools.access_mode = \"full\"");
    }
    let action = args["action"].as_str().unwrap_or("");
    let roots = inspectable_roots(shared);
    match action {
        "overview" => ok(overview(shared, &roots)),
        "host_metrics" => ok(host_metrics()),
        "list" => match resolve_target(&roots, args, true) {
            Ok((root_name, path)) => match list_dir(&root_name, &path) {
                Ok(v) => ok(v),
                Err(e) => fail(&e),
            },
            Err(e) => fail(&e),
        },
        "read" => match resolve_target(&roots, args, false) {
            Ok((root_name, path)) => {
                if let Some(start_line) = args["start_line"].as_u64() {
                    let max_lines = args["max_lines"].as_u64().map_or(DEFAULT_READ_LINES, |n| {
                        (n as usize).clamp(1, MAX_READ_LINES)
                    });
                    match read_lines(&root_name, &path, start_line.max(1) as usize, max_lines) {
                        Ok(v) => ok(v),
                        Err(e) => fail(&e),
                    }
                } else {
                    let offset = args["offset"].as_u64().unwrap_or(0);
                    let limit = args["limit"].as_u64().map_or(DEFAULT_READ_BYTES, |n| {
                        (n as usize).clamp(1, MAX_READ_BYTES)
                    });
                    match read_slice(&root_name, &path, offset, limit) {
                        Ok(v) => ok(v),
                        Err(e) => fail(&e),
                    }
                }
            }
            Err(e) => fail(&e),
        },
        "tail" => match resolve_target(&roots, args, false) {
            Ok((root_name, path)) => {
                let lines = args["limit"].as_u64().map_or(DEFAULT_TAIL_LINES, |n| {
                    (n as usize).clamp(1, MAX_TAIL_LINES)
                });
                match tail_file(&root_name, &path, lines) {
                    Ok(v) => ok(v),
                    Err(e) => fail(&e),
                }
            }
            Err(e) => fail(&e),
        },
        "search" => {
            let Some(query) = args["q"].as_str().filter(|s| s.len() >= 2) else {
                return fail("search requires q (at least 2 characters)");
            };
            let limit = args["limit"].as_u64().map_or(DEFAULT_SEARCH_HITS, |n| {
                (n as usize).clamp(1, MAX_SEARCH_HITS)
            });
            match resolve_target(&roots, args, true) {
                Ok((root_name, path)) => match search_path(&root_name, &path, query, limit) {
                    Ok(v) => ok(v),
                    Err(e) => fail(&e),
                },
                Err(e) => fail(&e),
            }
        }
        "db_tables" => match db_tables(&roots) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "db_query" => {
            let Some(sql) = args["sql"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return fail("db_query requires sql");
            };
            let limit = args["limit"]
                .as_u64()
                .map_or(DEFAULT_DB_ROWS, |n| (n as usize).clamp(1, MAX_DB_ROWS));
            match db_query(&roots, sql, limit) {
                Ok(v) => ok(v),
                Err(e) => fail(&e),
            }
        }
        "write" => match write_file_action(shared, &roots, args) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "edit" => match edit_file_action(shared, &roots, args) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "delete" => match delete_file_action(shared, &roots, args) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "identity_status" => match crate::identity::runtime_identity_status(shared) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "identity_accept" => match identity_accept_action(shared, args) {
            Ok(v) => ok(v),
            Err(e) => fail(&e),
        },
        "restart" => restart_service_action(shared, args),
        "restart_status" => restart_status_action(shared, args),
        _ => fail(
            "action must be one of: overview, host_metrics, list, read, tail, search, db_tables, db_query, write, edit, delete, identity_status, identity_accept, restart, restart_status",
        ),
    }
}

fn ok(result: Value) -> (u16, Value) {
    (200, json!({"ok": true, "result": result}))
}

fn fail(message: &str) -> (u16, Value) {
    (200, json!({"ok": false, "error": message}))
}

fn inspectable_roots(shared: &Shared) -> BTreeMap<&'static str, PathBuf> {
    let mut map = BTreeMap::new();
    let root = &shared.config.paths.root;
    if let Ok(canon) = fs::canonicalize(root) {
        map.insert("node_root", canon);
    }
    for (name, candidate) in [
        ("config", root.join("config")),
        ("current_state", shared.config.paths.current_state()),
        ("logs", root.join("logs")),
    ] {
        if let Ok(canon) = fs::canonicalize(&candidate) {
            map.insert(name, canon);
        }
    }
    if let Some(dialogue) = &shared.config.dialogue
        && let Ok(canon) = fs::canonicalize(&dialogue.dir)
    {
        map.insert("individual", canon);
    }
    if let Some(nas) = &shared.config.nas
        && nas.root.join(&nas.marker).exists()
        && let Ok(canon) = fs::canonicalize(&nas.root)
    {
        map.insert("nas", canon);
    }
    if let Some(repo) = shared.config.tools.git_repositories.first()
        && let Ok(canon) = fs::canonicalize(&repo.path)
    {
        map.insert("workspace", canon);
    }
    if let Ok(canon) = fs::canonicalize(root.join("knowledge/skills")) {
        map.insert("skills", canon);
    }
    if let Some(research) = &shared.config.tools.research_dir
        && let Ok(canon) = fs::canonicalize(research)
    {
        map.insert("research", canon);
    } else if let Ok(canon) = fs::canonicalize(root.join("knowledge/research")) {
        map.insert("research", canon);
    }
    map
}

fn overview(shared: &Shared, roots: &BTreeMap<&'static str, PathBuf>) -> Value {
    let roots_json: BTreeMap<String, String> = roots
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.display().to_string()))
        .collect();
    let services: Vec<&str> = shared
        .config
        .tools
        .services
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    json!({
        "access_mode": shared.config.tools.access_mode.as_str(),
        "node_id": shared.config.node.id,
        "role": shared.config.node.role.as_str(),
        "roots": roots_json,
        "services": services,
        "write_enabled": true,
        "restart_enabled": !services.is_empty(),
        "secret_policy": "credential and secret files (secrets.env, *.env, *token*, *secret*, *.key, *.pem, auth.json, etc.) and canonical SQLite files are always refused",
    })
}

fn is_secret_component(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    // Allow benign template/example and code/doc names (e.g. `.env.example`,
    // `test_tokenizer.py`, `semantic-token-language-cortex.md`, `push-secrets.sh`).
    if lower.ends_with(".example")
        || lower.ends_with(".sample")
        || lower.contains("tokenizer")
        || lower.ends_with(".rs")
        || lower.ends_with(".md")
        || lower.ends_with(".py")
        || lower.ends_with(".sh")
    {
        return false;
    }
    if lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || lower == "auth.json"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
    {
        return true;
    }
    ["secret", "token", "credential", "passwd", "password"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn contains_secret_path(path: &Path, root: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .any(|c| c.as_os_str().to_str().is_some_and(is_secret_component))
}

fn is_binary_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "sqlite"
            | "sqlite-wal"
            | "sqlite-shm"
            | "db"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "pdf"
            | "zip"
            | "gz"
            | "tar"
            | "zst"
            | "wasm"
            | "so"
            | "dylib"
            | "o"
    )
}

fn resolve_target(
    roots: &BTreeMap<&'static str, PathBuf>,
    args: &Value,
    allow_empty_path: bool,
) -> Result<(String, PathBuf), String> {
    let raw_path = args["path"].as_str().unwrap_or("").trim();
    let root_arg = args["root"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (root_name, root_dir, candidate) = if !raw_path.is_empty()
        && Path::new(raw_path).is_absolute()
    {
        let canon = fs::canonicalize(raw_path)
            .map_err(|_| format!("path not found or unreadable: {raw_path}"))?;
        let matched = roots
            .iter()
            .filter(|(_, r)| canon.starts_with(r))
            .max_by_key(|(_, r)| r.components().count())
            .ok_or_else(|| format!("path is outside allowed self-inspection roots: {raw_path}"))?;
        ((*matched.0).to_owned(), matched.1.clone(), canon)
    } else {
        let rname = root_arg.unwrap_or("node_root");
        let root_dir = roots
            .get(rname)
            .ok_or_else(|| format!("root {rname:?} is not available on this node"))?
            .clone();
        if raw_path.is_empty() {
            if !allow_empty_path {
                return Err("path is required".to_owned());
            }
            (rname.to_owned(), root_dir.clone(), root_dir)
        } else {
            let joined = root_dir.join(raw_path);
            let canon = fs::canonicalize(&joined)
                .map_err(|_| format!("path not found or unreadable: {raw_path}"))?;
            if !canon.starts_with(&root_dir) {
                return Err("path escapes allowed root".to_owned());
            }
            (rname.to_owned(), root_dir, canon)
        }
    };

    if contains_secret_path(&candidate, &root_dir) {
        return Err("access to secret or credential files is refused".to_owned());
    }
    Ok((root_name, candidate))
}

fn list_dir(root_name: &str, dir: &Path) -> Result<Value, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let mut entries = Vec::new();
    let read_dir = fs::read_dir(dir).map_err(|e| format!("failed to read directory: {e}"))?;
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_secret_component(&name) {
            continue;
        }
        let meta = entry.metadata().ok();
        let kind = match meta.as_ref() {
            Some(m) if m.is_dir() => "dir",
            Some(m) if m.is_file() => "file",
            _ => "other",
        };
        let bytes = meta.as_ref().map_or(0, fs::Metadata::len);
        entries.push((name, kind, bytes));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = entries.len() > MAX_LIST_ENTRIES;
    entries.truncate(MAX_LIST_ENTRIES);
    let items: Vec<Value> = entries
        .into_iter()
        .map(|(name, kind, bytes)| json!({"name": name, "kind": kind, "bytes": bytes}))
        .collect();
    Ok(json!({
        "root": root_name,
        "path": dir.display().to_string(),
        "entries": items,
        "truncated": truncated,
    }))
}

fn read_slice(root_name: &str, path: &Path, offset: u64, limit: usize) -> Result<Value, String> {
    if !path.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if is_binary_extension(path) {
        return Err("binary file cannot be read as text".to_owned());
    }
    let mut file = File::open(path).map_err(|e| format!("failed to open file: {e}"))?;
    let total_bytes = file.metadata().map_err(|e| e.to_string())?.len();
    let start = offset.min(total_bytes);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| format!("seek failed: {e}"))?;
    let mut buf = vec![0u8; limit];
    let n = file
        .read(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    buf.truncate(n);
    if buf.contains(&0) {
        return Err("binary content detected; refusing text read".to_owned());
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let next_offset = start + n as u64;
    Ok(json!({
        "root": root_name,
        "path": path.display().to_string(),
        "offset": start,
        "bytes_read": n,
        "total_bytes": total_bytes,
        "eof": next_offset >= total_bytes,
        "content": text,
    }))
}

fn read_lines(
    root_name: &str,
    path: &Path,
    start_line: usize,
    max_lines: usize,
) -> Result<Value, String> {
    if !path.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if is_binary_extension(path) {
        return Err("binary file cannot be read as text".to_owned());
    }
    let meta = fs::metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if meta.len() > MAX_SEARCH_FILE_BYTES {
        return Err(format!(
            "file exceeds {MAX_SEARCH_FILE_BYTES} bytes; use byte offset/limit or tail"
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    if bytes.contains(&0) {
        return Err("binary content detected; refusing text read".to_owned());
    }
    let text = String::from_utf8_lossy(&bytes);
    let all_lines: Vec<&str> = text.lines().collect();
    let total_lines = all_lines.len();
    let start_idx = start_line.saturating_sub(1).min(total_lines);
    let end_idx = (start_idx + max_lines).min(total_lines);
    let mut numbered = String::new();
    for (offset, line) in all_lines[start_idx..end_idx].iter().enumerate() {
        let lineno = start_idx + offset + 1;
        numbered.push_str(&format!("{lineno}: {line}\n"));
    }
    Ok(json!({
        "root": root_name,
        "path": path.display().to_string(),
        "start_line": start_idx + 1,
        "end_line": end_idx,
        "total_lines": total_lines,
        "eof": end_idx >= total_lines,
        "content": numbered,
    }))
}

fn tail_file(root_name: &str, path: &Path, max_lines: usize) -> Result<Value, String> {
    if !path.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if is_binary_extension(path) {
        return Err("binary file cannot be tailed as text".to_owned());
    }
    let mut file = File::open(path).map_err(|e| format!("failed to open file: {e}"))?;
    let total_bytes = file.metadata().map_err(|e| e.to_string())?.len();
    let window = (MAX_READ_BYTES as u64).min(total_bytes);
    let start = total_bytes.saturating_sub(window);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| format!("seek failed: {e}"))?;
    let mut buf = Vec::with_capacity(window as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    if buf.contains(&0) {
        return Err("binary content detected; refusing text tail".to_owned());
    }
    let text = String::from_utf8_lossy(&buf);
    let all_lines: Vec<&str> = text.lines().collect();
    let keep = all_lines.len().min(max_lines);
    let tail = all_lines[all_lines.len() - keep..].join("\n");
    Ok(json!({
        "root": root_name,
        "path": path.display().to_string(),
        "total_bytes": total_bytes,
        "lines_returned": keep,
        "content": tail,
    }))
}

fn search_path(root_name: &str, target: &Path, query: &str, limit: usize) -> Result<Value, String> {
    let mut hits = Vec::new();
    let mut files_scanned = 0usize;
    let mut truncated = false;
    let mut stack = vec![target.to_path_buf()];
    while let Some(current) = stack.pop() {
        if hits.len() >= limit || files_scanned >= MAX_SEARCH_FILES {
            truncated = true;
            break;
        }
        if current.is_dir() {
            if let Ok(rd) = fs::read_dir(&current) {
                let mut children: Vec<PathBuf> = rd
                    .flatten()
                    .filter(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        !is_secret_component(&name)
                            && !matches!(
                                name.as_str(),
                                ".git"
                                    | "target"
                                    | "node_modules"
                                    | ".venv"
                                    | "__pycache__"
                                    | "dist"
                                    | "build"
                                    | "bin"
                                    | "backups"
                            )
                    })
                    .map(|e| e.path())
                    .collect();
                children.sort();
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
            }
            continue;
        }
        if !current.is_file() || is_binary_extension(&current) {
            continue;
        }
        let Ok(meta) = fs::metadata(&current) else {
            continue;
        };
        if meta.len() > MAX_SEARCH_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(&current) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        files_scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (idx, line) in text.lines().enumerate() {
            if line.contains(query) {
                let snippet: String = line.chars().take(240).collect();
                hits.push(json!({
                    "path": current.display().to_string(),
                    "line": idx + 1,
                    "snippet": snippet,
                }));
                if hits.len() >= limit {
                    truncated = true;
                    break;
                }
            }
        }
    }
    Ok(json!({
        "root": root_name,
        "path": target.display().to_string(),
        "query": query,
        "files_scanned": files_scanned,
        "hits": hits,
        "truncated": truncated,
    }))
}

fn open_individual_db_readonly(
    roots: &BTreeMap<&'static str, PathBuf>,
) -> Result<(PathBuf, Connection), String> {
    let ind = roots
        .get("individual")
        .ok_or_else(|| "individual root is not available on this node".to_owned())?;
    let db_path = ind.join("kamimusuhi.sqlite");
    if !db_path.is_file() {
        return Err(format!(
            "individual database not found at {}",
            db_path.display()
        ));
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("failed to open individual database read-only: {e}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(3))
        .map_err(|e| format!("busy_timeout failed: {e}"))?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| format!("failed to enforce query_only: {e}"))?;
    Ok((db_path, conn))
}

fn db_tables(roots: &BTreeMap<&'static str, PathBuf>) -> Result<Value, String> {
    let (db_path, conn) = open_individual_db_readonly(roots)?;
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|e| format!("failed to list tables: {e}"))?;
    let names: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| format!("failed to query tables: {e}"))?
        .filter_map(Result::ok)
        .collect();
    let mut tables = Vec::with_capacity(names.len());
    for name in names {
        let escaped = name.replace('"', "\"\"");
        let count: Option<i64> = conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{escaped}\""), [], |row| {
                row.get(0)
            })
            .ok();
        tables.push(json!({"name": name, "rows": count}));
    }
    Ok(json!({
        "db_path": db_path.display().to_string(),
        "tables": tables,
    }))
}

fn validate_readonly_sql(sql: &str) -> Result<String, String> {
    let cleaned = sql.trim().trim_end_matches(';').trim();
    if cleaned.is_empty() {
        return Err("sql must not be empty".to_owned());
    }
    if cleaned.contains(';') {
        return Err("multiple SQL statements are not allowed".to_owned());
    }
    let upper = cleaned.to_ascii_uppercase();
    let first = upper.split_whitespace().next().unwrap_or("");
    if !matches!(first, "SELECT" | "WITH" | "PRAGMA" | "EXPLAIN") {
        return Err(
            "only read-only SELECT, WITH, PRAGMA, or EXPLAIN queries are allowed".to_owned(),
        );
    }
    for forbidden in [
        "INSERT", "UPDATE", "DELETE", "DROP", "ALTER", "CREATE", "REPLACE", "ATTACH", "DETACH",
        "VACUUM", "REINDEX",
    ] {
        if upper
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|tok| tok == forbidden)
        {
            return Err(format!("mutating SQL keyword {forbidden} is not allowed"));
        }
    }
    Ok(cleaned.to_owned())
}

fn sqlite_value_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            if text.chars().count() > 2000 {
                let clipped: String = text.chars().take(2000).collect();
                json!(format!("{clipped}…"))
            } else {
                json!(text)
            }
        }
        ValueRef::Blob(bytes) => json!(format!("<blob {} bytes>", bytes.len())),
    }
}

fn db_query(
    roots: &BTreeMap<&'static str, PathBuf>,
    sql: &str,
    max_rows: usize,
) -> Result<Value, String> {
    let cleaned = validate_readonly_sql(sql)?;
    let (db_path, conn) = open_individual_db_readonly(roots)?;
    let mut stmt = conn
        .prepare(&cleaned)
        .map_err(|e| format!("SQL prepare failed: {e}"))?;
    let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let col_count = columns.len();
    let mut rows_iter = stmt
        .query([])
        .map_err(|e| format!("SQL query failed: {e}"))?;
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut approx_bytes = 0usize;
    while let Some(row) = rows_iter
        .next()
        .map_err(|e| format!("SQL row fetch failed: {e}"))?
    {
        if rows.len() >= max_rows || approx_bytes >= MAX_READ_BYTES {
            truncated = true;
            break;
        }
        let mut obj = serde_json::Map::with_capacity(col_count);
        for (idx, column) in columns.iter().enumerate() {
            let val = row
                .get_ref(idx)
                .map(sqlite_value_to_json)
                .unwrap_or(Value::Null);
            approx_bytes += val.to_string().len() + column.len() + 4;
            obj.insert(column.clone(), val);
        }
        rows.push(Value::Object(obj));
    }
    Ok(json!({
        "db_path": db_path.display().to_string(),
        "columns": columns,
        "rows": rows,
        "row_count": rows.len(),
        "truncated": truncated,
    }))
}

fn host_metrics() -> Value {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let hostname = run_quick("hostname", &[])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let load_average = read_load_average();
    let uptime_secs = read_uptime_secs();
    let memory = read_memory_metrics();
    let thermal_celsius = read_thermal_zones();
    let disks = read_disk_metrics();
    let top_processes = read_top_processes();
    let tooling = detect_tooling();

    json!({
        "hostname": hostname,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu_cores": cpu_cores,
        "load_average": load_average,
        "uptime_secs": uptime_secs,
        "memory": memory,
        "thermal_celsius": thermal_celsius,
        "disks": disks,
        "top_processes": top_processes,
        "tooling": tooling,
    })
}

fn run_quick(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn read_load_average() -> Option<[f64; 3]> {
    if let Ok(text) = fs::read_to_string("/proc/loadavg") {
        let nums: Vec<f64> = text
            .split_whitespace()
            .take(3)
            .filter_map(|t| t.parse::<f64>().ok())
            .collect();
        if nums.len() == 3 {
            return Some([nums[0], nums[1], nums[2]]);
        }
    }
    if let Some(text) = run_quick("sysctl", &["-n", "vm.loadavg"]) {
        let nums: Vec<f64> = text
            .trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
            .split_whitespace()
            .take(3)
            .filter_map(|t| t.parse::<f64>().ok())
            .collect();
        if nums.len() == 3 {
            return Some([nums[0], nums[1], nums[2]]);
        }
    }
    None
}

fn read_uptime_secs() -> Option<u64> {
    let text = fs::read_to_string("/proc/uptime").ok()?;
    let first = text.split_whitespace().next()?;
    first.parse::<f64>().ok().map(|v| v.max(0.0) as u64)
}

fn read_memory_metrics() -> Value {
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        let mut kb = BTreeMap::<String, u64>::new();
        for line in text.lines() {
            if let Some((k, rest)) = line.split_once(':')
                && let Some(val) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u64>().ok())
            {
                kb.insert(k.trim().to_owned(), val);
            }
        }
        let total = kb.get("MemTotal").copied().unwrap_or(0);
        let avail = kb
            .get("MemAvailable")
            .copied()
            .or_else(|| kb.get("MemFree").copied())
            .unwrap_or(0);
        let used = total.saturating_sub(avail);
        let swap_total = kb.get("SwapTotal").copied().unwrap_or(0);
        let swap_free = kb.get("SwapFree").copied().unwrap_or(0);
        let swap_used = swap_total.saturating_sub(swap_free);
        let used_pct = if total > 0 {
            ((used as f64 / total as f64) * 1000.0).round() / 10.0
        } else {
            0.0
        };
        return json!({
            "total_mib": total / 1024,
            "available_mib": avail / 1024,
            "used_mib": used / 1024,
            "used_pct": used_pct,
            "swap_total_mib": swap_total / 1024,
            "swap_used_mib": swap_used / 1024,
        });
    }
    if let Some(total_bytes) =
        run_quick("sysctl", &["-n", "hw.memsize"]).and_then(|s| s.trim().parse::<u64>().ok())
    {
        return json!({
            "total_mib": total_bytes / (1024 * 1024),
        });
    }
    Value::Null
}

fn read_thermal_zones() -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("thermal_zone") {
            continue;
        }
        let path = entry.path();
        let Ok(temp_raw) = fs::read_to_string(path.join("temp")) else {
            continue;
        };
        let Ok(milli_c) = temp_raw.trim().parse::<i64>() else {
            continue;
        };
        let label = fs::read_to_string(path.join("type"))
            .map(|s| s.trim().to_owned())
            .unwrap_or(name);
        out.insert(label, ((milli_c as f64) / 100.0).round() / 10.0);
    }
    out
}

fn read_disk_metrics() -> Vec<Value> {
    let mut targets: Vec<&str> = vec!["/"];
    for candidate in ["/home", "/srv"] {
        if Path::new(candidate).exists() {
            targets.push(candidate);
        }
    }
    let mut args = vec!["-Pk"];
    args.extend(targets);
    let Some(output) = run_quick("df", &args) else {
        return Vec::new();
    };
    let mut seen_mounts = std::collections::HashSet::new();
    let mut disks = Vec::new();
    for line in output.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let mount = cols[5..].join(" ");
        if !seen_mounts.insert(mount.clone()) {
            continue;
        }
        let total_kb = cols[1].parse::<u64>().unwrap_or(0);
        let used_kb = cols[2].parse::<u64>().unwrap_or(0);
        let avail_kb = cols[3].parse::<u64>().unwrap_or(0);
        disks.push(json!({
            "filesystem": cols[0],
            "mount": mount,
            "total_gib": ((total_kb as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0,
            "used_gib": ((used_kb as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0,
            "avail_gib": ((avail_kb as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0,
            "capacity": cols[4],
        }));
    }
    disks
}

fn read_top_processes() -> Vec<Value> {
    let output = if cfg!(target_os = "linux") {
        run_quick(
            "ps",
            &["-eo", "pid,pcpu,pmem,rss,comm,args", "--sort=-pcpu"],
        )
    } else {
        run_quick("ps", &["-eo", "pid,pcpu,pmem,rss,comm,args", "-r"])
    };
    let Some(output) = output else {
        return Vec::new();
    };
    let mut procs = Vec::new();
    for line in output.lines().skip(1).take(10) {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let cpu_pct = parts
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let mem_pct = parts
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let rss_kib = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let comm = parts.next().unwrap_or("").to_owned();
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        let cmd_preview: String = rest.chars().take(160).collect();
        procs.push(json!({
            "pid": pid,
            "cpu_pct": cpu_pct,
            "mem_pct": mem_pct,
            "rss_mib": rss_kib / 1024,
            "comm": comm,
            "cmd": cmd_preview,
        }));
    }
    procs
}

fn detect_tooling() -> BTreeMap<String, Option<String>> {
    let search_path = crate::host_exec::enriched_path();
    let dirs: Vec<&str> = search_path.split(':').filter(|s| !s.is_empty()).collect();
    let mut found = BTreeMap::new();
    for bin in ["cargo", "rustc", "cargo-kani", "git", "rg", "python3"] {
        let hit = dirs
            .iter()
            .map(|d| Path::new(d).join(bin))
            .find(|p| p.is_file())
            .map(|p| p.display().to_string());
        found.insert(bin.to_owned(), hit);
    }
    let rustxng = Path::new("/srv/kamimusuhi/mcp/rustxng/rustxng");
    if rustxng.is_file() {
        found.insert("rustxng".to_owned(), Some(rustxng.display().to_string()));
    }
    found
}

fn resolve_writable_target(
    roots: &BTreeMap<&'static str, PathBuf>,
    args: &Value,
    must_exist: bool,
) -> Result<(String, PathBuf, PathBuf), String> {
    let raw_path = args["path"].as_str().unwrap_or("").trim();
    if raw_path.is_empty() {
        return Err("path is required".to_owned());
    }
    if Path::new(raw_path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("parent directory traversal ('..') is not allowed".to_owned());
    }

    let root_arg = args["root"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (root_name, root_dir, raw_candidate) = if Path::new(raw_path).is_absolute() {
        let p = PathBuf::from(raw_path);
        // Find longest matching allowed root by canonicalizing the nearest existing ancestor.
        let mut probe = p.as_path();
        let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();
        while !probe.exists() {
            let Some(name) = probe.file_name() else {
                return Err(format!("invalid path: {raw_path}"));
            };
            tail_parts.push(name.to_owned());
            let Some(parent) = probe.parent() else {
                return Err(format!("invalid path: {raw_path}"));
            };
            probe = parent;
        }
        let canon_ancestor =
            fs::canonicalize(probe).map_err(|_| format!("path ancestor unreadable: {raw_path}"))?;
        let mut resolved = canon_ancestor;
        for part in tail_parts.into_iter().rev() {
            resolved.push(part);
        }
        let matched = roots
            .iter()
            .filter(|(_, r)| resolved.starts_with(r))
            .max_by_key(|(_, r)| r.components().count())
            .ok_or_else(|| format!("path is outside allowed self roots: {raw_path}"))?;
        ((*matched.0).to_owned(), matched.1.clone(), resolved)
    } else {
        let rname = root_arg.unwrap_or("node_root");
        let root_dir = roots
            .get(rname)
            .ok_or_else(|| format!("root {rname:?} is not available on this node"))?
            .clone();
        let joined = root_dir.join(raw_path);
        let mut probe = joined.as_path();
        let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();
        while !probe.exists() {
            let Some(name) = probe.file_name() else {
                return Err(format!("invalid path: {raw_path}"));
            };
            tail_parts.push(name.to_owned());
            let Some(parent) = probe.parent() else {
                return Err(format!("invalid path: {raw_path}"));
            };
            probe = parent;
        }
        let canon_ancestor =
            fs::canonicalize(probe).map_err(|_| format!("path ancestor unreadable: {raw_path}"))?;
        let mut resolved = canon_ancestor;
        for part in tail_parts.into_iter().rev() {
            resolved.push(part);
        }
        if !resolved.starts_with(&root_dir) {
            return Err("path escapes allowed root".to_owned());
        }
        (rname.to_owned(), root_dir, resolved)
    };

    if must_exist && !raw_candidate.exists() {
        return Err(format!("path not found: {}", raw_candidate.display()));
    }
    if raw_candidate.is_dir() {
        return Err(format!(
            "cannot modify directory as a file: {}",
            raw_candidate.display()
        ));
    }
    if contains_secret_path(&raw_candidate, &root_dir) {
        return Err("modifying secret or credential files is refused".to_owned());
    }
    if is_binary_extension(&raw_candidate) {
        return Err("modifying binary or SQLite files directly is refused".to_owned());
    }
    let file_name = raw_candidate
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if file_name == "identity-manifest.json" {
        return Err(
            "modifying identity-manifest.json directly is refused; use action='identity_accept'"
                .to_owned(),
        );
    }
    if root_name == "nas" {
        let rel_str = raw_candidate
            .strip_prefix(&root_dir)
            .unwrap_or(&raw_candidate)
            .to_string_lossy()
            .to_ascii_lowercase();
        if rel_str.starts_with("knowledge/obsidian/") || rel_str == "knowledge/obsidian" {
            return Err(
                "direct writes to NAS Obsidian vault via self_inspect are refused to prevent git desync; use mcp__obsidian__* tools instead"
                    .to_owned(),
            );
        }
    }
    Ok((root_name, root_dir, raw_candidate))
}

fn validate_file_content(path: &Path, content: &str) -> Result<(), String> {
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "content exceeds maximum write limit ({MAX_WRITE_BYTES} bytes)"
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if file_name == "resident.json" {
        let parsed: Config = serde_json::from_str(content)
            .map_err(|e| format!("invalid resident.json syntax/schema: {e}"))?;
        parsed
            .validate()
            .map_err(|e| format!("resident.json validation failed: {e}"))?;
    } else if file_name == "runtime.json" {
        let parsed: kamimusuhi_runtime::config::RuntimeConfig = serde_json::from_str(content)
            .map_err(|e| format!("invalid runtime.json syntax/schema: {e}"))?;
        if parsed.config_version != kamimusuhi_runtime::config::RuntimeConfig::VERSION {
            return Err(format!(
                "runtime.json config_version must be {}",
                kamimusuhi_runtime::config::RuntimeConfig::VERSION
            ));
        }
        parsed
            .provider_timeout()
            .map_err(|e| format!("runtime.json provider_timeout invalid: {e}"))?;
        if let Some(tools) = &parsed.tools {
            tools
                .to_backend()
                .validate()
                .map_err(|e| format!("runtime.json tools invalid: {e}"))?;
        }
    } else if file_name == "agent-executors.json" {
        let parsed: Value = serde_json::from_str(content)
            .map_err(|e| format!("invalid agent-executors.json syntax: {e}"))?;
        if !parsed.get("executors").is_some_and(Value::is_array) {
            return Err("agent-executors.json must contain an executors[] array".to_owned());
        }
    } else if file_name.ends_with(".json") {
        let _: Value =
            serde_json::from_str(content).map_err(|e| format!("invalid JSON syntax: {e}"))?;
    }
    Ok(())
}

fn maybe_backup(
    shared: &Shared,
    root_name: &str,
    path: &Path,
    enabled: bool,
) -> Result<Option<String>, String> {
    if !enabled || !path.is_file() {
        return Ok(None);
    }
    let ts = crate::util::unix_now();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let bak_path = if root_name == "workspace" {
        // Keep git working tree clean: store workspace backups under node_root/backups/self-inspect/
        let dir = shared
            .config
            .paths
            .root
            .join("backups/self-inspect/workspace");
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create workspace backup dir: {e}"))?;
        dir.join(format!("{file_name}.bak-self-{ts}"))
    } else {
        path.with_file_name(format!("{file_name}.bak-self-{ts}"))
    };
    let existing =
        fs::read(path).map_err(|e| format!("failed to read existing file for backup: {e}"))?;
    crate::util::atomic_write(&bak_path, &existing)
        .map_err(|e| format!("failed to write backup file: {e}"))?;
    Ok(Some(bak_path.display().to_string()))
}

fn is_individual_runtime_json(shared: &Shared, target: &Path) -> bool {
    let Some(dialogue) = &shared.config.dialogue else {
        return false;
    };
    let Ok(dir) = fs::canonicalize(&dialogue.dir) else {
        return false;
    };
    target == dir.join("runtime.json")
}

/// Apply an update to `individual/runtime.json` without tripping mid-turn
/// `ensure_identity()` or deadlocking `identity-use.lock`.
///
/// If a dialogue turn is currently in flight, the validated content is staged
/// to `current_state/staged-runtime.json` and a background worker waits for
/// active turns to drain before atomically writing `runtime.json`, running
/// `identity-accept`, and recycling warm dialogue hosts.
fn apply_runtime_json_update(
    shared: &Shared,
    action: &str,
    root_name: &str,
    target: &Path,
    content: &str,
    backup_enabled: bool,
    auto_accept: bool,
) -> Result<Value, String> {
    let digest = content_digest(content.as_bytes());
    let in_flight = crate::dialogue::active_turn_count() > 0;
    if in_flight {
        let staged_path = shared
            .config
            .paths
            .current_state()
            .join("staged-runtime.json");
        if let Some(parent) = staged_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create current_state: {e}"))?;
        }
        crate::util::atomic_write(&staged_path, content.as_bytes())
            .map_err(|e| format!("failed to stage runtime.json: {e}"))?;
        let marker = if auto_accept {
            Some(crate::identity::write_pending_self_accept(
                shared,
                "self_inspect runtime.json edit",
            )?)
        } else {
            None
        };
        let target_owned = target.to_path_buf();
        let root_owned = root_name.to_owned();
        let action_owned = action.to_owned();
        let bytes_len = content.len();
        let digest_owned = digest.clone();
        let spool = std::sync::Arc::clone(&shared.spool);
        let hosts = shared.dialogue_hosts.clone();
        let dialogue_info = shared
            .config
            .dialogue
            .as_ref()
            .map(|d| (d.runtime_binary.clone(), d.dir.clone()));
        let identity_ctx = crate::identity::context(shared).ok().map(|v| v.to_string());
        let backup_dir = shared.config.paths.root.join("backups/self-inspect");
        std::thread::Builder::new()
            .name("apply-staged-runtime".to_owned())
            .spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while crate::dialogue::active_turn_count() > 0
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
                if let Ok(bytes) = fs::read(&staged_path) {
                    if backup_enabled && target_owned.is_file() {
                        let _ = fs::create_dir_all(&backup_dir);
                        let ts = crate::util::unix_now();
                        let bak = backup_dir.join(format!("runtime.json.bak-self-{ts}"));
                        if let Ok(old) = fs::read(&target_owned) {
                            let _ = crate::util::atomic_write(&bak, &old);
                        }
                    }
                    let write_ok = crate::util::atomic_write(&target_owned, &bytes).is_ok();
                    let _ = fs::remove_file(&staged_path);
                    let accept_result = if write_ok
                        && auto_accept
                        && let (Some((bin, dir)), Some(ctx)) = (dialogue_info, identity_ctx)
                    {
                        hosts.clear();
                        let res =
                            crate::identity::runtime_identity_accept_with_paths(&bin, &dir, &ctx);
                        if let Some(m) = marker {
                            let _ = fs::remove_file(m);
                        }
                        Some(res)
                    } else {
                        hosts.clear();
                        None
                    };
                    let _ = spool.append(
                        "logs/self-inspect-writes",
                        json!({
                            "action": format!("{action_owned}_staged_runtime_apply"),
                            "root": root_owned,
                            "path": target_owned.display().to_string(),
                            "bytes": bytes_len,
                            "digest": digest_owned,
                            "write_ok": write_ok,
                            "identity_accept": accept_result.map(|r| match r {
                                Ok(v) => json!({"ok": true, "result": v}),
                                Err(e) => json!({"ok": false, "error": e}),
                            }),
                        }),
                    );
                }
            })
            .map_err(|e| format!("failed to spawn staged runtime applier: {e}"))?;
        audit_write(shared, action, root_name, target, content.len(), &digest);
        return Ok(json!({
            "root": root_name,
            "path": target.display().to_string(),
            "bytes_written": content.len(),
            "digest": digest,
            "staged_until_turn_end": true,
            "auto_accept_identity": auto_accept,
            "note": "runtime.json update validated and staged; it will be written, identity-accepted, and loaded on the next turn automatically once this turn finishes",
        }));
    }

    let backup_path = maybe_backup(shared, root_name, target, backup_enabled)?;
    crate::util::atomic_write(target, content.as_bytes())
        .map_err(|e| format!("failed to write runtime.json: {e}"))?;
    shared.dialogue_hosts.clear();
    let identity_result = if auto_accept
        && let Some(dialogue) = &shared.config.dialogue
        && let Ok(ctx) = crate::identity::context(shared)
    {
        match crate::identity::runtime_identity_accept_with_paths(
            &dialogue.runtime_binary,
            &dialogue.dir,
            &ctx.to_string(),
        ) {
            Ok(v) => Some(json!({"ok": true, "result": v})),
            Err(e) => Some(json!({"ok": false, "error": e})),
        }
    } else {
        None
    };
    audit_write(shared, action, root_name, target, content.len(), &digest);
    Ok(json!({
        "root": root_name,
        "path": target.display().to_string(),
        "bytes_written": content.len(),
        "digest": digest,
        "backup": backup_path,
        "staged_until_turn_end": false,
        "identity_accept": identity_result,
    }))
}

fn identity_accept_action(shared: &Shared, args: &Value) -> Result<Value, String> {
    let reason = args["reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("self_inspect identity_accept");
    let Some(dialogue) = &shared.config.dialogue else {
        return Err("dialogue is not configured on this node".to_owned());
    };
    let ctx = crate::identity::context(shared)?.to_string();
    let marker = crate::identity::write_pending_self_accept(shared, reason)?;
    if crate::dialogue::active_turn_count() == 0 {
        let res = crate::identity::runtime_identity_accept_with_paths(
            &dialogue.runtime_binary,
            &dialogue.dir,
            &ctx,
        );
        let _ = fs::remove_file(&marker);
        shared.dialogue_hosts.clear();
        let val = res?;
        audit_write(
            shared,
            "identity_accept",
            "individual",
            &dialogue.dir.join("identity-manifest.json"),
            0,
            reason,
        );
        return Ok(json!({
            "deferred": false,
            "reason": reason,
            "result": val,
        }));
    }
    let bin = dialogue.runtime_binary.clone();
    let dir = dialogue.dir.clone();
    let hosts = shared.dialogue_hosts.clone();
    let spool = std::sync::Arc::clone(&shared.spool);
    let reason_owned = reason.to_owned();
    std::thread::Builder::new()
        .name("post-turn-identity-accept".to_owned())
        .spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while crate::dialogue::active_turn_count() > 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            hosts.clear();
            let res = crate::identity::runtime_identity_accept_with_paths(&bin, &dir, &ctx);
            let _ = fs::remove_file(&marker);
            let _ = spool.append(
                "logs/self-inspect-writes",
                json!({
                    "action": "identity_accept_post_turn",
                    "reason": reason_owned,
                    "ok": res.is_ok(),
                    "detail": match res {
                        Ok(v) => v,
                        Err(e) => json!({"error": e}),
                    },
                }),
            );
        })
        .map_err(|e| format!("failed to spawn post-turn identity_accept worker: {e}"))?;
    Ok(json!({
        "deferred": true,
        "reason": reason,
        "note": "identity_accept queued to run automatically once the active turn releases identity-use.lock (zero deadlock); also armed for reboot if resident restarts first",
    }))
}

fn audit_write(shared: &Shared, action: &str, root: &str, path: &Path, bytes: usize, digest: &str) {
    let _ = shared.spool.append(
        "logs/self-inspect-writes",
        json!({
            "action": action,
            "root": root,
            "path": path.display().to_string(),
            "bytes": bytes,
            "digest": digest,
        }),
    );
}

fn write_file_action(
    shared: &Shared,
    roots: &BTreeMap<&'static str, PathBuf>,
    args: &Value,
) -> Result<Value, String> {
    let Some(content) = args["content"].as_str() else {
        return Err("write requires string content".to_owned());
    };
    let (root_name, _root_dir, target) = resolve_writable_target(roots, args, false)?;
    validate_file_content(&target, content)?;

    let create_dirs = args["create_dirs"].as_bool().unwrap_or(true);
    if let Some(parent) = target.parent()
        && !parent.exists()
    {
        if create_dirs {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create parent directory: {e}"))?;
        } else {
            return Err(format!(
                "parent directory does not exist: {}",
                parent.display()
            ));
        }
    }

    let backup_enabled = args["backup"].as_bool().unwrap_or(true);
    if is_individual_runtime_json(shared, &target) {
        let auto_accept = args["accept_identity"].as_bool().unwrap_or(true);
        return apply_runtime_json_update(
            shared,
            "write",
            &root_name,
            &target,
            content,
            backup_enabled,
            auto_accept,
        );
    }

    let backup_path = maybe_backup(shared, &root_name, &target, backup_enabled)?;
    crate::util::atomic_write(&target, content.as_bytes())
        .map_err(|e| format!("failed to write file: {e}"))?;
    let digest = content_digest(content.as_bytes());
    audit_write(shared, "write", &root_name, &target, content.len(), &digest);

    Ok(json!({
        "root": root_name,
        "path": target.display().to_string(),
        "bytes_written": content.len(),
        "digest": digest,
        "backup": backup_path,
    }))
}

fn edit_file_action(
    shared: &Shared,
    roots: &BTreeMap<&'static str, PathBuf>,
    args: &Value,
) -> Result<Value, String> {
    let Some(needle) = args["target"].as_str().filter(|s| !s.is_empty()) else {
        return Err("edit requires non-empty target".to_owned());
    };
    let Some(replacement) = args["replacement"].as_str() else {
        return Err("edit requires string replacement".to_owned());
    };
    let replace_all = args["replace_all"].as_bool().unwrap_or(false);
    let (root_name, _root_dir, target_path) = resolve_writable_target(roots, args, true)?;

    let existing =
        fs::read_to_string(&target_path).map_err(|e| format!("failed to read UTF-8 file: {e}"))?;
    let matches = existing.matches(needle).count();
    if matches == 0 {
        return Err("target text not found in file".to_owned());
    }
    if !replace_all && matches > 1 {
        return Err(format!(
            "target matched {matches} times; pass replace_all=true or a more specific target"
        ));
    }
    let updated = if replace_all {
        existing.replace(needle, replacement)
    } else {
        existing.replacen(needle, replacement, 1)
    };
    validate_file_content(&target_path, &updated)?;

    let backup_enabled = args["backup"].as_bool().unwrap_or(true);
    if is_individual_runtime_json(shared, &target_path) {
        let auto_accept = args["accept_identity"].as_bool().unwrap_or(true);
        let mut res = apply_runtime_json_update(
            shared,
            "edit",
            &root_name,
            &target_path,
            &updated,
            backup_enabled,
            auto_accept,
        )?;
        if let Some(map) = res.as_object_mut() {
            map.insert(
                "replacements".to_owned(),
                json!(if replace_all { matches } else { 1 }),
            );
        }
        return Ok(res);
    }

    let backup_path = maybe_backup(shared, &root_name, &target_path, backup_enabled)?;
    crate::util::atomic_write(&target_path, updated.as_bytes())
        .map_err(|e| format!("failed to write edited file: {e}"))?;
    let digest = content_digest(updated.as_bytes());
    audit_write(
        shared,
        "edit",
        &root_name,
        &target_path,
        updated.len(),
        &digest,
    );

    Ok(json!({
        "root": root_name,
        "path": target_path.display().to_string(),
        "replacements": if replace_all { matches } else { 1 },
        "bytes_written": updated.len(),
        "digest": digest,
        "backup": backup_path,
    }))
}

fn delete_file_action(
    shared: &Shared,
    roots: &BTreeMap<&'static str, PathBuf>,
    args: &Value,
) -> Result<Value, String> {
    let (root_name, _root_dir, target_path) = resolve_writable_target(roots, args, true)?;
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        file_name.as_str(),
        "resident.json" | "identity-manifest.json" | "runtime.json"
    ) {
        return Err(format!("deleting protected file {file_name:?} is refused"));
    }
    let backup_enabled = args["backup"].as_bool().unwrap_or(true);
    let backup_path = maybe_backup(shared, &root_name, &target_path, backup_enabled)?;
    fs::remove_file(&target_path).map_err(|e| format!("failed to delete file: {e}"))?;
    audit_write(shared, "delete", &root_name, &target_path, 0, "deleted");

    Ok(json!({
        "root": root_name,
        "path": target_path.display().to_string(),
        "deleted": true,
        "backup": backup_path,
    }))
}

fn restart_service_action(shared: &Shared, args: &Value) -> (u16, Value) {
    let service = args["service"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("resident");
    let is_self = shared
        .config
        .tools
        .services
        .iter()
        .any(|s| s.name == service && s.self_service);
    let accept_identity = args["accept_identity"].as_bool().unwrap_or(is_self);
    if accept_identity && is_self {
        let reason = args["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("self_inspect restart");
        let _ = crate::identity::write_pending_self_accept(shared, reason);
    }
    let mut payload = json!({
        "action": "restart",
        "name": service,
    });
    if let Some(req_id) = args["request_id"].as_str().filter(|s| !s.is_empty()) {
        payload["request_id"] = json!(req_id);
    }
    if let Some(delay) = args["delay_secs"].as_u64() {
        payload["delay_secs"] = json!(delay);
    }
    let (status, mut reply) = crate::service_control::call(shared, &payload);
    if reply["ok"] == true
        && is_self
        && let Some(obj) = reply["result"].as_object_mut()
    {
        obj.insert(
            "auto_accept_identity_on_boot".to_owned(),
            json!(accept_identity),
        );
    }
    (status, reply)
}

fn restart_status_action(shared: &Shared, args: &Value) -> (u16, Value) {
    let Some(req_id) = args["request_id"].as_str().filter(|s| !s.is_empty()) else {
        return fail("restart_status requires request_id");
    };
    crate::service_control::call(
        shared,
        &json!({
            "action": "request_status",
            "request_id": req_id,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DialogueConfig, NodeConfig, NodeRole, PathsConfig};
    use crate::spool::Spool;

    fn test_shared(root: &Path, access_mode: AccessMode) -> Shared {
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("current_state")).unwrap();
        fs::create_dir_all(root.join("runtime/individual")).unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        let mut config = Config {
            node: NodeConfig {
                id: "test-node".to_owned(),
                role: NodeRole::Continuity,
                listen: "127.0.0.1:0".to_owned(),
                token_env: String::new(),
                capabilities: Vec::new(),
            },
            paths: PathsConfig {
                root: root.to_path_buf(),
                spool_warn_bytes: 1024 * 1024,
            },
            nas: None,
            peers: Vec::new(),
            tiers: Vec::new(),
            routing: Default::default(),
            hai_account: None,
            kcore: None,
            snapshot: None,
            dialogue: Some(DialogueConfig {
                runtime_binary: PathBuf::from("/bin/true"),
                dir: root.join("runtime/individual"),
                privacy: "unconstrained".to_owned(),
                timeout_secs: 30,
                max_concurrent: 1,
                session_idle_secs: 60,
                host_max: 2,
            }),
            cognition: None,
            memory_stall: Default::default(),
            libraries: Vec::new(),
            mcp_servers: Vec::new(),
            jobs: Vec::new(),
            intervals: Default::default(),
            task_plane: None,
            commitments: Default::default(),
            intercom: Default::default(),
            tool_judge: Default::default(),
            tools: Default::default(),
            self_improvement: None,
            delegation: Default::default(),
            social: None,
            feed: Default::default(),
        };
        config.tools.access_mode = access_mode;
        let spool = Spool::new(config.paths.spool(), "test-node").unwrap();
        Shared::new(config, spool, 1, None)
    }

    #[test]
    fn standard_mode_refuses_self_inspect_and_omits_definition() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Standard);
        let listed = crate::tools::list_with(&shared, true);
        let has_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "self_inspect");
        assert!(!has_tool);
        let (status, reply) = call(&shared, &json!({"action": "overview"}));
        assert_eq!(status, 200);
        assert_eq!(reply["ok"], false);
    }

    #[test]
    fn full_mode_reads_configs_and_refuses_secrets_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("outside.txt"), "nope").unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);
        fs::write(
            dir.path().join("config/resident.json"),
            r#"{"tiers":[{"name":"hai_qwen27b"}]}"#,
        )
        .unwrap();
        fs::write(dir.path().join("config/secrets.env"), "API_KEY=supersecret").unwrap();
        fs::write(dir.path().join("config/node_token"), "tok-123").unwrap();
        fs::write(
            dir.path().join("runtime/individual/trace.jsonl"),
            "line1\nline2\nline3\n",
        )
        .unwrap();

        let listed = crate::tools::list_with(&shared, true);
        let has_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "self_inspect");
        assert!(has_tool);

        // Overview + read resident.json by absolute path
        let (_, ov) = call(&shared, &json!({"action": "overview"}));
        assert_eq!(ov["ok"], true);
        assert_eq!(ov["result"]["access_mode"], "full");

        let res_path = dir.path().join("config/resident.json");
        let (_, rd) = call(
            &shared,
            &json!({"action": "read", "path": res_path.display().to_string()}),
        );
        assert_eq!(rd["ok"], true);
        assert!(
            rd["result"]["content"]
                .as_str()
                .unwrap()
                .contains("hai_qwen27b")
        );

        // Tail trace.jsonl
        let (_, tl) = call(
            &shared,
            &json!({"action": "tail", "root": "individual", "path": "trace.jsonl", "limit": 2}),
        );
        assert_eq!(tl["ok"], true);
        assert_eq!(tl["result"]["content"], "line2\nline3");

        // List hides secrets.env and node_token
        let (_, ls) = call(&shared, &json!({"action": "list", "root": "config"}));
        let names: Vec<&str> = ls["result"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["resident.json"]);

        // Direct read of secrets.env, node_token, and outside path must fail
        let (_, sec) = call(
            &shared,
            &json!({"action": "read", "root": "config", "path": "secrets.env"}),
        );
        assert_eq!(sec["ok"], false);
        let (_, tok) = call(
            &shared,
            &json!({"action": "read", "root": "config", "path": "node_token"}),
        );
        assert_eq!(tok["ok"], false);
        let (_, esc) = call(
            &shared,
            &json!({"action": "read", "path": outside.path().join("outside.txt").display().to_string()}),
        );
        assert_eq!(esc["ok"], false);
    }

    #[test]
    fn full_mode_audits_sqlite_read_only_and_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);
        let db_path = dir.path().join("runtime/individual/kamimusuhi.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE c0_proposals (proposal_id TEXT, target TEXT, status TEXT);
                 INSERT INTO c0_proposals VALUES ('p1', 'retrieval.episodic_top_k', 'accepted');",
            )
            .unwrap();
        }
        let (_, tables) = call(&shared, &json!({"action": "db_tables"}));
        assert_eq!(tables["ok"], true);
        assert_eq!(tables["result"]["tables"][0]["name"], "c0_proposals");
        assert_eq!(tables["result"]["tables"][0]["rows"], 1);

        let (_, queried) = call(
            &shared,
            &json!({"action": "db_query", "sql": "SELECT proposal_id, status FROM c0_proposals"}),
        );
        assert_eq!(queried["ok"], true);
        assert_eq!(queried["result"]["rows"][0]["proposal_id"], "p1");
        assert_eq!(queried["result"]["rows"][0]["status"], "accepted");

        let (_, write_attempt) = call(
            &shared,
            &json!({"action": "db_query", "sql": "DELETE FROM c0_proposals"}),
        );
        assert_eq!(write_attempt["ok"], false);
    }

    #[test]
    fn full_mode_reports_host_metrics() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);
        let (_, metrics) = call(&shared, &json!({"action": "host_metrics"}));
        assert_eq!(metrics["ok"], true);
        assert!(metrics["result"]["cpu_cores"].as_u64().unwrap_or(0) >= 1);
        assert!(metrics["result"]["os"].as_str().is_some());
        assert!(metrics["result"]["disks"].is_array());
        assert!(metrics["result"]["tooling"].is_object());
    }

    #[test]
    fn full_mode_supports_validated_write_edit_delete_and_restart_routing() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);

        // 1. Create a new file under current_state, edit it, then delete it.
        let (_, wr) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "current_state",
                "path": "notes/self-test.txt",
                "content": "hello world\n",
                "backup": false
            }),
        );
        assert_eq!(wr["ok"], true);
        assert_eq!(
            fs::read_to_string(dir.path().join("current_state/notes/self-test.txt")).unwrap(),
            "hello world\n"
        );

        let (_, ed) = call(
            &shared,
            &json!({
                "action": "edit",
                "root": "current_state",
                "path": "notes/self-test.txt",
                "target": "world",
                "replacement": "mio",
                "backup": true
            }),
        );
        assert_eq!(ed["ok"], true);
        assert!(ed["result"]["backup"].as_str().is_some());
        assert_eq!(
            fs::read_to_string(dir.path().join("current_state/notes/self-test.txt")).unwrap(),
            "hello mio\n"
        );

        let (_, del) = call(
            &shared,
            &json!({
                "action": "delete",
                "root": "current_state",
                "path": "notes/self-test.txt",
                "backup": false
            }),
        );
        assert_eq!(del["ok"], true);
        assert!(
            !dir.path()
                .join("current_state/notes/self-test.txt")
                .exists()
        );

        // 2. resident.json rejects invalid config BEFORE writing (never bricks node).
        let (_, bad_cfg) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "config",
                "path": "resident.json",
                "content": "{\"not_a_valid_config\": true}"
            }),
        );
        assert_eq!(bad_cfg["ok"], false);
        assert!(bad_cfg["error"].as_str().unwrap().contains("resident.json"));

        // 3. Refuses secret files, SQLite files, traversal, and protected deletes.
        let (_, sec_wr) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "config",
                "path": "secrets.env",
                "content": "NOPE=1\n"
            }),
        );
        assert_eq!(sec_wr["ok"], false);

        let (_, db_wr) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "individual",
                "path": "kamimusuhi.sqlite",
                "content": "corrupt"
            }),
        );
        assert_eq!(db_wr["ok"], false);

        let (_, trav) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "config",
                "path": "../escape.txt",
                "content": "escape"
            }),
        );
        assert_eq!(trav["ok"], false);

        // 4. Restart delegates cleanly to service_control (unconfigured service fails cleanly).
        let (_, rst) = call(&shared, &json!({"action": "restart"}));
        assert_eq!(rst["ok"], false);
        assert!(rst["error"].as_str().unwrap().contains("not configured"));

        // 5. runtime.json validation rejects invalid schema before writing;
        //    identity-manifest.json is always refused for write/edit.
        let (_, bad_rt) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "individual",
                "path": "runtime.json",
                "content": "{\"config_version\": 999}"
            }),
        );
        assert_eq!(bad_rt["ok"], false);
        assert!(bad_rt["error"].as_str().unwrap().contains("runtime.json"));

        let (_, manifest_wr) = call(
            &shared,
            &json!({
                "action": "write",
                "root": "individual",
                "path": "identity-manifest.json",
                "content": "{}"
            }),
        );
        assert_eq!(manifest_wr["ok"], false);
        assert!(
            manifest_wr["error"]
                .as_str()
                .unwrap()
                .contains("identity-manifest.json")
        );

        // 6. Line-numbered UTF-8 read works cleanly without splitting multi-byte chars.
        fs::write(
            dir.path().join("current_state/jp.txt"),
            "一行目\n二行目\n三行目\n",
        )
        .unwrap();
        let (_, lrd) = call(
            &shared,
            &json!({
                "action": "read",
                "root": "current_state",
                "path": "jp.txt",
                "start_line": 2,
                "max_lines": 2
            }),
        );
        assert_eq!(lrd["ok"], true);
        assert_eq!(lrd["result"]["start_line"], 2);
        assert_eq!(lrd["result"]["end_line"], 3);
        assert_eq!(lrd["result"]["content"], "2: 二行目\n3: 三行目\n");

        // 7. Search skips .git/ and target/, and benign code/doc names are not blocked.
        fs::create_dir_all(dir.path().join("current_state/.git")).unwrap();
        fs::create_dir_all(dir.path().join("current_state/target")).unwrap();
        fs::write(dir.path().join("current_state/.git/HEAD"), "needle-hit").unwrap();
        fs::write(
            dir.path().join("current_state/target/out.txt"),
            "needle-hit",
        )
        .unwrap();
        fs::write(
            dir.path().join("current_state/semantic-token-notes.md"),
            "needle-hit in docs\n",
        )
        .unwrap();
        let (_, srch) = call(
            &shared,
            &json!({"action": "search", "root": "current_state", "q": "needle-hit"}),
        );
        assert_eq!(srch["ok"], true);
        let hits = srch["result"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0]["path"]
                .as_str()
                .unwrap()
                .ends_with("semantic-token-notes.md")
        );
    }
}

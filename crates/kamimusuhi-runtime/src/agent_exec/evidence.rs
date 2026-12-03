//! Structured ingestion of finished task results as attributed external
//! evidence.
//!
//! A harness result (report, diff, log) is *external material*: it may be
//! read, quoted and relied on operationally, but it is never a belief and
//! never validation. Ingestion turns the task result record into an
//! immutable bundle with provenance — who ran it, through which harness and
//! model, in which workspace, under which permissions — and materialises
//! the artifacts next to a manifest so a later reader can audit them
//! without reproducing the run.
//!
//! The manifest names the workspace domain it belongs to
//! ([`EVIDENCE_DOMAIN`]) and states `counts_as_validation: false`. That
//! boundary is structural, not a comment: nothing in this module writes
//! canonical identity or memory, and the result's own "succeeded" text is
//! only one input among provenance.
//!
//! Credentials are not expected in a result (harnesses run with a minimal
//! environment and results are built from adapter output), but a report can
//! quote a file it read. Ingestion therefore scans every artifact for
//! obvious secret shapes and redacts them before writing, recording how
//! many redactions happened.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Manifest schema version.
pub const EVIDENCE_SCHEMA: &str = "kamimusuhi.task-evidence.v1";
/// Workspace domain an ingested result belongs to.
pub const EVIDENCE_DOMAIN: &str = "EXTERNAL_RESOURCE_RESULT";
/// How the material is held: external content, never the individual's own.
pub const EVIDENCE_TRUST: &str = "external_content";
/// Authority class used by the workspace for external material.
pub const EVIDENCE_AUTHORITY: &str = "external_material";

/// One materialised artifact of an ingested task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskArtifact {
    /// `report` | `diff` | `log`.
    pub kind: String,
    /// Path relative to the evidence directory.
    pub path: String,
    pub bytes: u64,
    /// Content digest of what was written (after redaction).
    pub digest: String,
    pub redactions: u32,
}

/// The manifest of one ingested task result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestedEvidence {
    pub schema: String,
    pub evidence_id: String,
    pub task_id: String,
    pub domain: String,
    pub trust: String,
    pub authority: String,
    /// Always false: an outside agent's report never counts as validation.
    pub counts_as_validation: bool,
    pub validation_status: String,
    /// Unix seconds when the result was ingested.
    pub captured_at: u64,
    /// Digest over the artifact set; identifies this exact bundle.
    pub content_digest: String,
    pub redactions: u32,
    pub provenance: Value,
    pub artifacts: Vec<TaskArtifact>,
}

impl IngestedEvidence {
    /// The workspace item this evidence becomes. Same domain and authority
    /// as any other external resource result, with the task as its source.
    pub fn workspace_item(&self) -> Value {
        json!({
            "domain": self.domain,
            "authority": self.authority,
            "trust": self.trust,
            "counts_as_validation": self.counts_as_validation,
            "source_ref": {
                "kind": "agent_harness_task",
                "task_id": self.task_id,
                "evidence_id": self.evidence_id,
            },
            "content": {
                "evidence_id": self.evidence_id,
                "content_digest": self.content_digest,
                "artifacts": self.artifacts,
            },
            "captured_at": self.captured_at,
        })
    }
}

/// Where an ingest landed.
#[derive(Debug, Clone)]
pub struct IngestOutcome {
    pub manifest: IngestedEvidence,
    pub directory: PathBuf,
    /// True when an identical bundle was already present (a retry, not a
    /// second run).
    pub deduplicated: bool,
}

impl IngestOutcome {
    /// The reference recorded in the task result and status output.
    pub fn summary(&self) -> Value {
        json!({
            "manifest": self.directory.join("manifest.json").display().to_string(),
            "domain": EVIDENCE_DOMAIN,
            "content_digest": self.manifest.content_digest,
            "counts_as_validation": false,
            "deduplicated": self.deduplicated,
            "artifacts": self.manifest.artifacts,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceError {
    Invalid(&'static str),
    /// An existing bundle for the same task has different content. Evidence
    /// is immutable; a changed result is a new task, not an overwrite.
    Conflict(String),
    Io(String),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(detail) => write!(f, "invalid task evidence: {detail}"),
            Self::Conflict(detail) => write!(f, "task evidence conflict: {detail}"),
            Self::Io(detail) => write!(f, "task evidence i/o: {detail}"),
        }
    }
}

impl std::error::Error for EvidenceError {}

/// The attributed-evidence library of a task plane.
#[derive(Debug, Clone)]
pub struct TaskEvidenceStore {
    root: PathBuf,
}

impl TaskEvidenceStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Ingest one finished task result record (the shape written to
    /// `task-results/<task>.json`). Idempotent for an identical record.
    pub fn ingest(&self, result: &Value, captured_at: u64) -> Result<IngestOutcome, EvidenceError> {
        let task_id = result["task_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or(EvidenceError::Invalid("task_id is required"))?;
        let evidence_id = result["evidence_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map_or_else(|| format!("ev-task-{task_id}"), str::to_owned);
        let directory = self.root.join(safe_name(task_id));
        std::fs::create_dir_all(&directory)
            .map_err(|e| EvidenceError::Io(format!("{}: {e}", directory.display())))?;

        let manifest_path = directory.join("manifest.json");
        if let Some(existing) = read_manifest(&manifest_path) {
            return self.settle_existing(existing, &directory, task_id, result);
        }

        let mut artifacts = Vec::new();
        let report = report_text(result);
        artifacts.push(write_artifact(
            &directory,
            "report.md",
            "report",
            report.as_bytes(),
        )?);
        if let Some(patch) = result["patch"]
            .as_str()
            .filter(|path| !path.is_empty())
            .and_then(|path| std::fs::read(path).ok())
        {
            artifacts.push(write_artifact(&directory, "diff.patch", "diff", &patch)?);
        }
        let log = log_text(result);
        artifacts.push(write_artifact(
            &directory,
            "log.jsonl",
            "log",
            log.as_bytes(),
        )?);

        let content_digest = bundle_digest(&evidence_id, &artifacts);
        let redactions = artifacts.iter().map(|artifact| artifact.redactions).sum();
        let manifest = IngestedEvidence {
            schema: EVIDENCE_SCHEMA.to_owned(),
            evidence_id,
            task_id: task_id.to_owned(),
            domain: EVIDENCE_DOMAIN.to_owned(),
            trust: EVIDENCE_TRUST.to_owned(),
            authority: EVIDENCE_AUTHORITY.to_owned(),
            counts_as_validation: false,
            validation_status: "unvalidated".to_owned(),
            captured_at,
            content_digest,
            redactions,
            provenance: provenance(result, captured_at),
            artifacts,
        };
        let bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|e| EvidenceError::Io(e.to_string()))?;
        write_atomic(&manifest_path, &bytes)?;
        Ok(IngestOutcome {
            manifest,
            directory,
            deduplicated: false,
        })
    }

    /// A bundle with this task id already exists. Identical content is a
    /// retry; different content is refused rather than overwritten.
    fn settle_existing(
        &self,
        existing: Value,
        directory: &Path,
        task_id: &str,
        result: &Value,
    ) -> Result<IngestOutcome, EvidenceError> {
        // Compare the same deterministic digest the fresh path would make:
        // the artifact list is derived from the record, not from the files
        // on disk, so a deduplicated retry avoids rewriting them.
        let artifacts = planned_artifacts(result);
        let evidence_id = existing["evidence_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let digest = bundle_digest(&evidence_id, &artifacts);
        let same = existing["task_id"].as_str() == Some(task_id)
            && existing["content_digest"].as_str() == Some(digest.as_str());
        if !same {
            return Err(EvidenceError::Conflict(format!(
                "{task_id} already has a different evidence bundle"
            )));
        }
        let manifest: IngestedEvidence =
            serde_json::from_value(existing).map_err(|e| EvidenceError::Io(e.to_string()))?;
        Ok(IngestOutcome {
            manifest,
            directory: directory.to_path_buf(),
            deduplicated: true,
        })
    }

    /// Read a bundle manifest, by task id.
    pub fn read(&self, task_id: &str) -> Option<Value> {
        read_manifest(&self.root.join(safe_name(task_id)).join("manifest.json"))
    }
}

fn read_manifest(path: &Path) -> Option<Value> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// Artifacts a record would produce, without writing them. Used to compare
/// a retry against an existing bundle.
fn planned_artifacts(result: &Value) -> Vec<TaskArtifact> {
    let (report, report_redactions) = redact(&report_text(result));
    let report_digest = digest_bytes(report.as_bytes());
    let mut artifacts = vec![TaskArtifact {
        kind: "report".to_owned(),
        path: "report.md".to_owned(),
        bytes: report.len() as u64,
        digest: report_digest,
        redactions: report_redactions,
    }];
    if let Some(patch) = result["patch"].as_str().filter(|path| !path.is_empty())
        && let Ok(bytes) = std::fs::read(patch)
    {
        let (patch, redactions) = redact(&String::from_utf8_lossy(&bytes));
        artifacts.push(TaskArtifact {
            kind: "diff".to_owned(),
            path: "diff.patch".to_owned(),
            bytes: patch.len() as u64,
            digest: digest_bytes(patch.as_bytes()),
            redactions,
        });
    }
    let (log, log_redactions) = redact(&log_text(result));
    artifacts.push(TaskArtifact {
        kind: "log".to_owned(),
        path: "log.jsonl".to_owned(),
        bytes: log.len() as u64,
        digest: digest_bytes(log.as_bytes()),
        redactions: log_redactions,
    });
    artifacts
}

fn write_artifact(
    directory: &Path,
    name: &str,
    kind: &str,
    bytes: &[u8],
) -> Result<TaskArtifact, EvidenceError> {
    let (text, redactions) = redact(&String::from_utf8_lossy(bytes));
    write_atomic(&directory.join(name), text.as_bytes())?;
    Ok(TaskArtifact {
        kind: kind.to_owned(),
        path: name.to_owned(),
        bytes: text.len() as u64,
        digest: digest_bytes(text.as_bytes()),
        redactions,
    })
}

fn bundle_digest(evidence_id: &str, artifacts: &[TaskArtifact]) -> String {
    let mut material = format!("{EVIDENCE_SCHEMA}\n{evidence_id}");
    for artifact in artifacts {
        material.push_str(&format!(
            "\n{}:{}:{}",
            artifact.kind, artifact.path, artifact.digest
        ));
    }
    digest_bytes(material.as_bytes())
}

fn report_text(result: &Value) -> String {
    let mut out = format!(
        "# Task report {}\n\nTask: {}\nKind: {}\nExecutor: {}\nModel: {}\nBilling: {}\n",
        result["task_id"].as_str().unwrap_or("?"),
        result["objective"].as_str().unwrap_or(""),
        result["task_kind"].as_str().unwrap_or(""),
        result["executor"].as_str().unwrap_or(""),
        result["model"].as_str().unwrap_or("(harness default)"),
        result["billing"].as_str().unwrap_or("unknown"),
    );
    if let Some(error) = result["error"].as_str().filter(|error| !error.is_empty()) {
        out.push_str(&format!("\n## Error\n\n{error}\n"));
    }
    out.push_str("\n## Report\n\n");
    out.push_str(result["summary"].as_str().unwrap_or("(no report)"));
    out.push('\n');
    out
}

fn log_text(result: &Value) -> String {
    let mut out = String::new();
    for (ordinal, tool) in result["tool_activity"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .enumerate()
    {
        let line = json!({"tool": tool, "ordinal": ordinal});
        out.push_str(&line.to_string());
        out.push('\n');
    }
    let tail = json!({
        "event": "finished",
        "status": result["status"],
        "end": result["end"],
        "duration_ms": result["duration_ms"],
        "exit_code": result["exit_code"],
        "usage": result["usage"],
        "cost": result["cost"],
        "files_changed": result["files_changed"],
        "read_only_violation": result["read_only_violation"],
        "session_id": result["session_id"],
        "branch": result["branch"],
        "candidate_head": result["candidate_head"],
        "eval": result["eval"],
    });
    out.push_str(&tail.to_string());
    out.push('\n');
    out
}

fn provenance(result: &Value, captured_at: u64) -> Value {
    let mut provenance = result
        .get("provenance")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Value::Object(map) = &mut provenance {
        for key in [
            "task_kind",
            "executor",
            "adapter",
            "protocol",
            "model",
            "model_ref",
            "billing",
            "session_id",
            "diff_stat",
            "branch",
            "candidate_head",
        ] {
            map.insert(
                key.to_owned(),
                result.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        map.insert("evidence_source".to_owned(), json!("task_plane"));
        map.insert("captured_at".to_owned(), json!(captured_at));
        // Restated in provenance so a consumer that only reads this object
        // still sees the boundary.
        map.insert("counts_as_validation".to_owned(), json!(false));
    }
    provenance
}

/// A filesystem-safe task id. Task ids are generated (`t…`, `w.…`) but are
/// treated as untrusted input: only `[A-Za-z0-9._-]` survive, and a leading
/// dot is removed so the bundle can never escape the store.
fn safe_name(task_id: &str) -> String {
    let mut name: String = task_id
        .chars()
        .take(80)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while name.starts_with('.') {
        name.remove(0);
    }
    if name.is_empty() {
        "task".to_owned()
    } else {
        name
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), EvidenceError> {
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&temp, bytes)
        .map_err(|e| EvidenceError::Io(format!("{}: {e}", temp.display())))?;
    std::fs::rename(&temp, path).map_err(|e| EvidenceError::Io(format!("{}: {e}", path.display())))
}

/// Stable 64-bit FNV-1a digest. This is an integrity/dedup aid, not a
/// security boundary; it is stable across processes and Rust versions.
pub fn digest_bytes(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

const SECRET_MARKERS: [&str; 7] = [
    "api_key",
    "apikey",
    "api-key",
    "access_token",
    "secret",
    "password",
    "token",
];

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
}

/// Redact obvious credential shapes from text. Returns the cleaned text and
/// the number of redactions. Patterns:
///
/// * `sk-` followed by 16+ key characters (OpenAI-style keys);
/// * `Bearer <token>` with a long token;
/// * `api_key` / `token` / `secret` / `password` (and variants) followed by
///   `:` or `=` and a value of 12+ token characters.
pub fn redact(text: &str) -> (String, u32) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut redactions = 0u32;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"sk-") {
            let start = i + 3;
            let end = run_end(bytes, start, |byte| {
                byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
            });
            if end - start >= 16 {
                out.push_str("[REDACTED]");
                redactions += 1;
                i = end;
                continue;
            }
        }
        if let Some(end) = bearer_end(bytes, i) {
            out.push_str("[REDACTED]");
            redactions += 1;
            i = end;
            continue;
        }
        if let Some((value_start, value_end)) = marker_value(bytes, i) {
            out.push_str(&text[i..value_start]);
            out.push_str("[REDACTED]");
            redactions += 1;
            i = value_end;
            continue;
        }
        let ch = text[i..].chars().next().expect("in-bounds char");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, redactions)
}

fn run_end(bytes: &[u8], start: usize, allowed: impl Fn(u8) -> bool) -> usize {
    let mut end = start;
    while end < bytes.len() && allowed(bytes[end]) {
        end += 1;
    }
    end
}

/// `Bearer <token>` → end of the token (including the word and space, so
/// the whole thing becomes one `[REDACTED]`).
fn bearer_end(bytes: &[u8], i: usize) -> Option<usize> {
    const WORD: &[u8] = b"bearer";
    if i + WORD.len() > bytes.len()
        || !bytes[i..i + WORD.len()].eq_ignore_ascii_case(WORD)
        || (i > 0 && word_byte(bytes[i - 1]))
    {
        return None;
    }
    let mut cursor = i + WORD.len();
    if cursor >= bytes.len() || !bytes[cursor].is_ascii_whitespace() {
        return None;
    }
    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    let end = run_end(bytes, cursor, token_byte);
    (end - cursor >= 20).then_some(end)
}

/// A key marker followed by `:`/`=` and a value: returns the value span.
fn marker_value(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let marker = SECRET_MARKERS.iter().find(|marker| {
        let end = i + marker.len();
        end <= bytes.len()
            && bytes[i..end].eq_ignore_ascii_case(marker.as_bytes())
            && (i == 0 || !word_byte(bytes[i - 1]))
            && (end == bytes.len() || !word_byte(bytes[end]))
    })?;
    let mut cursor = i + marker.len();
    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor >= bytes.len() || !matches!(bytes[cursor], b':' | b'=') {
        return None;
    }
    cursor += 1;
    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor < bytes.len() && matches!(bytes[cursor], b'"' | b'\'') {
        cursor += 1;
    }
    let value_start = cursor;
    let value_end = run_end(bytes, value_start, token_byte);
    (value_end - value_start >= 12).then_some((value_start, value_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result() -> Value {
        json!({
            "evidence_id": "ev-task-t1",
            "kind": "external_task_result",
            "task_id": "t1",
            "status": "done",
            "end": "succeeded",
            "objective": "inspect the router",
            "task_kind": "coding",
            "executor": "fake",
            "adapter": "generic",
            "protocol": "cli",
            "model": "fake-1",
            "model_ref": "fake:fake-1",
            "billing": "local",
            "session_id": "s-1",
            "summary": "route_gate.rs:120 holds the ceiling",
            "error": null,
            "files_changed": ["src/a.rs"],
            "read_only_violation": false,
            "tool_activity": ["read", "search"],
            "usage": {"input_tokens": 10, "output_tokens": 20},
            "cost": {"reported_usd": null, "estimated_usd": null, "billing": "local"},
            "duration_ms": 1_500,
            "exit_code": 0,
            "diff_stat": null,
            "branch": null,
            "candidate_head": null,
            "eval": null,
            "provenance": {
                "node": "test",
                "requested_by": "operator",
                "workspace": "ws",
                "permissions": "read_only",
                "routing": "明示指定",
                "started_at": "2026-12-03T00:00:00Z",
                "finished_at": "2026-12-03T00:00:02Z",
            },
        })
    }

    #[test]
    fn ingestion_keeps_attribution_and_never_claims_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TaskEvidenceStore::new(dir.path().join("library"));
        let outcome = store.ingest(&result(), 1_700_000_000).expect("ingest");
        assert!(!outcome.deduplicated);
        let manifest = &outcome.manifest;
        assert_eq!(manifest.domain, "EXTERNAL_RESOURCE_RESULT");
        assert_eq!(manifest.trust, "external_content");
        assert_eq!(manifest.authority, "external_material");
        assert!(!manifest.counts_as_validation);
        assert_eq!(manifest.validation_status, "unvalidated");
        assert_eq!(manifest.provenance["node"], "test");
        assert_eq!(manifest.provenance["executor"], "fake");
        assert_eq!(manifest.provenance["workspace"], "ws");
        assert_eq!(manifest.provenance["permissions"], "read_only");
        assert_eq!(manifest.provenance["counts_as_validation"], false);
        let kinds: Vec<&str> = manifest
            .artifacts
            .iter()
            .map(|artifact| artifact.kind.as_str())
            .collect();
        assert_eq!(kinds, ["report", "log"]);
        let report = std::fs::read_to_string(outcome.directory.join("report.md")).expect("report");
        assert!(report.contains("route_gate.rs:120"));
        let log = std::fs::read_to_string(outcome.directory.join("log.jsonl")).expect("log");
        assert!(log.contains("\"tool\":\"read\""));
        assert!(log.contains("\"event\":\"finished\""));
        // The workspace item names the same domain and cannot be mistaken
        // for a belief.
        let item = manifest.workspace_item();
        assert_eq!(item["domain"], "EXTERNAL_RESOURCE_RESULT");
        assert_eq!(item["authority"], "external_material");
        assert_eq!(item["counts_as_validation"], false);
        assert_eq!(item["source_ref"]["task_id"], "t1");
    }

    #[test]
    fn a_diff_is_materialised_when_the_record_names_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let patch = dir.path().join("t2.patch");
        std::fs::write(&patch, "diff --git a/x b/x\n+one line\n").expect("patch");
        let mut record = result();
        record["task_id"] = json!("t2");
        record["evidence_id"] = json!("ev-task-t2");
        record["patch"] = json!(patch.display().to_string());
        let store = TaskEvidenceStore::new(dir.path().join("library"));
        let outcome = store.ingest(&record, 1).expect("ingest");
        assert!(outcome.manifest.artifacts.iter().any(|a| a.kind == "diff"));
        let diff = std::fs::read_to_string(outcome.directory.join("diff.patch")).expect("diff");
        assert!(diff.contains("+one line"));
    }

    #[test]
    fn retries_deduplicate_and_changed_content_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TaskEvidenceStore::new(dir.path().join("library"));
        let first = store.ingest(&result(), 1).expect("first");
        let again = store.ingest(&result(), 2).expect("retry");
        assert!(again.deduplicated);
        assert_eq!(first.manifest.content_digest, again.manifest.content_digest);
        assert_eq!(again.manifest.captured_at, 1, "the original bundle stands");

        let mut changed = result();
        changed["summary"] = json!("a different report");
        let error = store.ingest(&changed, 3).expect_err("immutable");
        assert!(matches!(error, EvidenceError::Conflict(_)));
        // The original artifact was not overwritten.
        let report = std::fs::read_to_string(first.directory.join("report.md")).expect("report");
        assert!(report.contains("route_gate.rs:120"));
    }

    #[test]
    fn credentials_are_redacted_before_anything_is_written() {
        let mut record = result();
        record["summary"] = json!(
            "used api_key = sk-abcdefghijklmnopqrstuvwxyz012345 and\n\
             Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123456789\n\
             token: 0123456789abcdef and password=hunter2hunter2"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TaskEvidenceStore::new(dir.path().join("library"));
        let outcome = store.ingest(&record, 1).expect("ingest");
        let report = std::fs::read_to_string(outcome.directory.join("report.md")).expect("report");
        assert!(!report.contains("sk-abcdefghijklmnopqrstuvwxyz012345"));
        assert!(!report.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(!report.contains("hunter2hunter2"));
        assert!(report.contains("[REDACTED]"));
        assert!(outcome.manifest.redactions >= 3);
        // A benign word that merely starts with "token" is untouched.
        let (text, count) = redact("token count: 1234; task tokenizer ready");
        assert_eq!(text, "token count: 1234; task tokenizer ready");
        assert_eq!(count, 0);
    }

    #[test]
    fn task_ids_cannot_escape_the_store() {
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name("t1"), "t1");
        assert_eq!(safe_name(""), "task");
    }
}

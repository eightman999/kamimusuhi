//! `POST /v1/kamimusuhi/talk`: one turn with the individual.
//!
//! Each turn runs on the subject's persistent `kamimusuhi-runtime chat
//! --quiet` host (see `dialogue_host.rs`): one long-lived process keeps
//! the `DialogueSession` warm across turns against the canonical runtime
//! directory, so the reply comes from the Persona Core with the
//! individual's memory and continuity, and the turn is recorded by the
//! runtime itself.
//!
//! Up to `max_concurrent` turns run at once across hosts; the runtime
//! serializes the part that writes to the individual (writer claim and
//! draft submission) behind its own directory lock. Turns for the same
//! subject run one at a time, in arrival order, on the same host, so
//! each sees the previous one's reply in its context.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::DialogueConfig;
use crate::state::Shared;

/// Admission for dialogue turns: a global limit plus one turn per subject.
struct TurnGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

struct GateState {
    next_ticket: u64,
    /// Waiting (ticket, subject), oldest first.
    waiting: VecDeque<(u64, String)>,
    running: Vec<String>,
}

static GATE: TurnGate = TurnGate::new();

/// Number of dialogue turns currently executing on this node.
pub fn active_turn_count() -> usize {
    GATE.state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .running
        .len()
}

/// Holds one admitted turn; dropping it admits the next.
struct TurnSlot {
    gate: &'static TurnGate,
    subject: String,
}

impl TurnGate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(GateState {
                next_ticket: 0,
                waiting: VecDeque::new(),
                running: Vec::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn admit(&'static self, subject: &str, max_concurrent: usize) -> TurnSlot {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.waiting.push_back((ticket, subject.to_owned()));
        loop {
            // A turn may start when there is room and no earlier waiter for
            // its subject is ahead of it; a busy subject never blocks others.
            let ready = state.running.len() < max_concurrent.max(1)
                && !state.running.iter().any(|s| s == subject)
                && state
                    .waiting
                    .iter()
                    .find(|(_, s)| s == subject)
                    .is_some_and(|(t, _)| *t == ticket);
            if ready {
                state.waiting.retain(|(t, _)| *t != ticket);
                state.running.push(subject.to_owned());
                return TurnSlot {
                    gate: self,
                    subject: subject.to_owned(),
                };
            }
            state = self.changed.wait(state).unwrap_or_else(|p| p.into_inner());
        }
    }
}

impl Drop for TurnSlot {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(index) = state.running.iter().position(|s| *s == self.subject) {
            state.running.remove(index);
        }
        drop(state);
        self.gate.changed.notify_all();
    }
}

// Enforce the runtime limit *before* recording and dispatching the turn.
pub(crate) const MAX_MESSAGE_BYTES: usize = kamimusuhi_runtime::dialogue::MAX_INPUT_BYTES;

pub const SUBJECT_ERROR: &str = "subject must start with an alphanumeric and contain 1-64 chars of [A-Za-z0-9._-]; all is reserved for history";

/// Validate a single conversation, excluding cross-subject history selectors.
pub fn valid_subject(subject: &str) -> bool {
    subject != "all"
        && subject
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && subject.len() <= 64
        && subject
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn request_subject(request: &Value) -> Option<&str> {
    match request.as_object()?.get("subject") {
        None => Some("local-user"),
        Some(value) => value.as_str(),
    }
}

/// Returns (HTTP status, body).
pub fn talk(shared: &Shared, config: &DialogueConfig, request: &Value) -> (u16, Value) {
    talk_inner(shared, config, request, None)
}

/// A timeout or a lost reply can follow a committed turn. Only replay an
/// internal delivery when the resident positively ruled out dispatch.
pub(crate) fn retryable_before_dispatch(status: u16, reply: &Value) -> bool {
    (500..600).contains(&status) && reply["dispatched"].as_bool() == Some(false)
}

/// Run a deferred-delivery social turn (`defer_delivery: true`) on `subject`'s warm host.
pub fn run_social_turn(
    shared: &Shared,
    config: &DialogueConfig,
    subject: &str,
    message: &str,
    social_context: &Value,
    initiative: Option<&Value>,
) -> (u16, Value) {
    let request = json!({
        "message": message,
        "subject": subject,
    });
    talk_inner(shared, config, &request, Some((social_context, initiative)))
}

/// Run a non-turn social maintenance/verification command (`verify_delivery`,
/// `abort_proposal`, `social_redact`, `social_retention`) on `subject`'s host.
pub fn run_social_host_action(
    shared: &Shared,
    config: &DialogueConfig,
    subject: &str,
    request: Value,
) -> Result<Value, (u16, Value)> {
    if !valid_subject(subject) {
        return Err((400, json!({"error": SUBJECT_ERROR})));
    }
    if !config.dir.join("kamimusuhi.sqlite").is_file() {
        return Err((
            503,
            json!({"error": "individual is not initialized on this node"}),
        ));
    }
    let identity_context =
        crate::identity::context(shared).map_err(|reason| (409, json!({"error": reason})))?;
    let _slot = GATE.admit(subject, config.max_concurrent);
    let spec = crate::dialogue_host::HostSpec {
        runtime_binary: config.runtime_binary.clone(),
        dir: config.dir.clone(),
        subject: subject.to_owned(),
        privacy: config.privacy.clone(),
        env: vec![(
            crate::identity::CONTEXT_ENV.to_owned(),
            identity_context.to_string(),
        )],
    };
    match shared.dialogue_hosts.command_with_identity(
        &spec,
        request,
        Duration::from_secs(config.timeout_secs),
        Some(&identity_context),
    ) {
        Ok(outcome) => Ok(outcome.reply),
        Err(crate::dialogue_host::HostError::Timeout)
        | Err(crate::dialogue_host::HostError::Spawn(_))
        | Err(crate::dialogue_host::HostError::Io(_)) => Err((
            504,
            json!({"error": "social host timed out or unavailable"}),
        )),
        Err(crate::dialogue_host::HostError::Refused(_)) => {
            Err((502, json!({"error":"response refused"})))
        }
        Err(crate::dialogue_host::HostError::Dead(err, _))
        | Err(crate::dialogue_host::HostError::Child(err, _)) => Err((502, json!({"error": err}))),
    }
}

fn talk_inner(
    shared: &Shared,
    config: &DialogueConfig,
    request: &Value,
    social: Option<(&Value, Option<&Value>)>,
) -> (u16, Value) {
    let message = request.get("message").and_then(Value::as_str).unwrap_or("");
    let subject = request_subject(request).unwrap_or_default();
    if message.trim().is_empty() || message.len() > MAX_MESSAGE_BYTES {
        return (
            400,
            json!({"error": format!("message must be nonempty and at most {MAX_MESSAGE_BYTES} UTF-8 bytes")}),
        );
    }
    if !valid_subject(subject) {
        return (400, json!({"error": SUBJECT_ERROR}));
    }
    if !config.dir.join("kamimusuhi.sqlite").is_file() {
        return (
            503,
            json!({"error": "individual is not initialized on this node"}),
        );
    }
    let identity_context = match crate::identity::context(shared) {
        Ok(context) => context,
        Err(reason) => return (409, json!({"error":reason})),
    };
    let _slot = GATE.admit(subject, config.max_concurrent);
    let task_id = shared.tasks.create(
        &shared.spool,
        crate::tasks::NewTask {
            title: &format!("対話: {message}"),
            kind: "dialogue",
            node: &shared.config.node.id,
            owner: "operator",
            status: crate::tasks::TaskStatus::InProgress,
            depends_on: Vec::new(),
            detail: json!({"subject": subject}),
        },
    );
    let finish = |status: crate::tasks::TaskStatus, note: &str| {
        shared.tasks.update(
            &shared.spool,
            &task_id,
            Some(status),
            Some(("system", note)),
            None,
        );
    };
    // Journal the intake before the turn runs: a message we received is
    // part of the dialogue history even if the runtime dies mid-turn —
    // timeout, crash, or a restart all leave this record behind. The
    // outcome lands as a second record under the same `task_id`.
    if shared
        .spool
        .append_sync(
            "conversations/dialogue",
            json!({
                "kind": "received",
                "subject": subject,
                "task_id": task_id,
                "message": message,
            }),
        )
        .is_err()
    {
        finish(
            crate::tasks::TaskStatus::Failed,
            "受付記録を保存できず、対話を開始しませんでした",
        );
        return (
            503,
            json!({"error":"intake_unavailable", "task_id":task_id, "dispatched":false}),
        );
    }
    shared.begin_turn(&task_id);
    let started = Instant::now();
    // The turn runs on the subject's persistent `chat --quiet` host:
    // one process keeps the DialogueSession warm across turns, so the
    // individual's relationship memory and session continuity carry over
    // instead of being born and dying per turn.
    let spec = crate::dialogue_host::HostSpec {
        runtime_binary: config.runtime_binary.clone(),
        dir: config.dir.clone(),
        subject: subject.to_owned(),
        privacy: config.privacy.clone(),
        env: vec![(
            crate::identity::CONTEXT_ENV.to_owned(),
            identity_context.to_string(),
        )],
    };
    let outcome = match social {
        Some((social_context, initiative)) => {
            let mut host_req = json!({
                "message": message,
                "turn": task_id,
                "defer_delivery": true,
                "social_context": social_context,
            });
            if let Some(init) = initiative {
                host_req["initiative"] = init.clone();
            }
            shared.dialogue_hosts.command_with_identity(
                &spec,
                host_req,
                Duration::from_secs(config.timeout_secs),
                Some(&identity_context),
            )
        }
        None => shared.dialogue_hosts.turn_with_identity(
            &spec,
            message,
            &task_id,
            Duration::from_secs(config.timeout_secs),
            Some(&identity_context),
        ),
    };
    let turn_routes = shared.take_turn_routes(&task_id);
    // Even a lost host reply can follow a committed turn.
    shared
        .memory_cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .invalidate();
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let reply = match outcome {
        Ok(outcome)
            if outcome.reply["response"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            outcome.reply
        }
        Ok(_) => {
            finish(
                crate::tasks::TaskStatus::Failed,
                "応答本文を確認できませんでした",
            );
            let _ = shared.spool.append_sync(
                "conversations/dialogue",
                json!({"kind":"failed", "subject":subject, "task_id":task_id,
                    "message":message, "error":"invalid_response", "latency_ms":latency_ms}),
            );
            return (502, json!({"error":"invalid_response","task_id":task_id}));
        }
        Err(crate::dialogue_host::HostError::Timeout) => {
            finish(crate::tasks::TaskStatus::Failed, "時間切れ");
            let _ = shared.spool.append_sync(
                "conversations/dialogue",
                json!({"kind": "failed", "subject": subject, "task_id": task_id,
                       "message": message, "error": "timeout", "latency_ms": latency_ms}),
            );
            return (504, json!({"error":"timeout", "task_id": task_id}));
        }
        Err(crate::dialogue_host::HostError::Spawn(error))
        | Err(crate::dialogue_host::HostError::Io(error)) => {
            finish(
                crate::tasks::TaskStatus::Failed,
                "対話プロセスに入力を渡せませんでした",
            );
            let _ = shared.spool.append_sync(
                "conversations/dialogue",
                json!({"kind": "failed", "subject": subject, "task_id": task_id,
                       "message": message, "error": "host_unavailable",
                       "detail": error, "latency_ms": latency_ms}),
            );
            return (
                504,
                json!({"error":"host_unavailable", "task_id": task_id, "dispatched": false}),
            );
        }
        Err(crate::dialogue_host::HostError::Refused(refusal)) => {
            finish(crate::tasks::TaskStatus::Failed, "応答評価で却下");
            let (_, routes, routes_truncated) = turn_routes.finish(shared, &refusal);
            let _ = shared.spool.append_sync(
                "conversations/dialogue",
                json!({
                    "kind":"failed", "subject":subject, "task_id":task_id, "message":message,
                    "error":"gate_refused", "latency_ms":latency_ms,
                    "routes":routes, "routes_truncated":routes_truncated,
                }),
            );
            return (
                502,
                json!({"error":"gate_refused","task_id":task_id,"routes":routes,"routes_truncated":routes_truncated}),
            );
        }
        Err(crate::dialogue_host::HostError::Dead(reason, tail))
        | Err(crate::dialogue_host::HostError::Child(reason, tail)) => {
            // Do not publish a host's stderr, which may include an identity
            // review token or a provider's diagnostic payload.
            let review = std::iter::once(&reason).chain(&tail).any(|s| {
                s.contains("identity change requires explicit acceptance")
                    || s.contains("IDENTITY_ACCEPT_REQUIRED")
            });
            let code = if review {
                "identity_review_required"
            } else {
                "generation_failed"
            };
            finish(crate::tasks::TaskStatus::Failed, "応答生成に失敗");
            let _ = shared.spool.append_sync(
                "conversations/dialogue",
                json!({"kind": "failed", "subject": subject, "task_id": task_id,
                       "message": message, "error":code, "latency_ms": latency_ms}),
            );
            return (
                if review { 409 } else { 502 },
                json!({"error":code, "task_id":task_id}),
            );
        }
    };
    let preview: String = reply["response"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect();
    let tool_calls = reply
        .get("tool_calls")
        .cloned()
        .unwrap_or_else(|| json!([]));
    // Whether anything keeps running after this reply: delegated
    // tasks, or a promise that only the operator can now start.
    // A host-run review turn judges finished work; it takes nothing on.
    let is_initiative = social.is_some_and(|(_, init)| init.is_some());
    let background = if request["purpose"] == crate::task_review::PURPOSE || is_initiative {
        Value::Null
    } else {
        crate::background::background(
            shared,
            &task_id,
            subject,
            message,
            reply["response"].as_str().unwrap_or(""),
            &tool_calls,
        )
    };
    let (route, routes, routes_truncated) = turn_routes.finish(shared, &reply);
    let journal_kind = if social.is_some() {
        "proposed"
    } else {
        "answered"
    };
    let history_saved = shared
        .spool
        .append_sync(
            "conversations/dialogue",
            json!({
                "kind": journal_kind,
                "subject": subject,
                "task_id": task_id,
                "latency_ms": latency_ms,
                "message": message,
                "response": reply.get("response"),
                "turn_id": reply.get("turn_id"),
                "session_id": reply.get("session_id"),
                "individual_id": reply.get("individual_id"),
                "tool_calls": tool_calls,
                "background": background,
                "route": route,
                "routes": routes, "routes_truncated": routes_truncated,
            }),
        )
        .is_ok();
    // The runtime may already have committed the turn. Preserve its
    // answer on a journal fault and never encourage automatic replay.
    if history_saved {
        finish(
            crate::tasks::TaskStatus::Done,
            &format!("応答 {latency_ms}ms: {preview}"),
        );
    } else {
        finish(
            crate::tasks::TaskStatus::AwaitingOperator,
            "応答生成済み。履歴の保存に失敗しました。再送前に正本を確認してください",
        );
    }
    (
        200,
        json!({
            "history_saved": history_saved,
            "task_id": task_id,
            "session_id":reply.get("session_id"),
            "history_messages":reply.get("history_messages"),
            "response": reply.get("response"),
            "response_digest": reply.get("response_digest"),
            "delivery_state": reply.get("delivery_state"),
            "social_memory": reply.get("social_memory"),
            "individual_id": reply.get("individual_id"),
            "turn_id": reply.get("turn_id"),
            "subject": subject,
            "latency_ms": latency_ms,
            "tier": route["tier"],
            "route": route,
            "routes": routes, "routes_truncated": routes_truncated,
            "tool_calls": tool_calls,
            "background": background,
            "reference_lookups": reply.get("reference_lookups"),
        }),
    )
}

/// Fold one record's `subject` + `ts` into the newest-timestamp map.
fn note_latest_turn(
    latest: &mut std::collections::BTreeMap<String, String>,
    subject: Option<&str>,
    ts: &str,
) {
    if let Some(subject) = subject.filter(|s| !s.is_empty()) {
        let entry = latest.entry(subject.to_owned()).or_default();
        if ts >= entry.as_str() {
            *entry = ts.to_owned();
        }
    }
}

/// The two fields `history` needs from a journal line, borrowed straight
/// from it. Unknown fields are validated and skipped without building a
/// `Value` tree or allocating a map; lines serde cannot borrow (escapes in
/// these fields, non-string values, duplicate keys, malformed JSON) make
/// [`fast_head`] return `None`, and the caller falls back to the full parse.
#[derive(serde::Deserialize)]
struct JournalHead<'a> {
    #[serde(default, borrow)]
    subject: Option<&'a str>,
    #[serde(default, borrow)]
    ts: Option<&'a str>,
}

/// The top-level `subject` and `ts` of one journal line, read without
/// building a [`serde_json::Value`] tree. `None` means "not provably
/// readable fast"; the caller then parses the line in full, so accepted
/// lines always agree with `Value` field access.
fn fast_head(line: &str) -> Option<(Option<&str>, Option<&str>)> {
    // Serde also accepts positional arrays for structs, but the journal
    // looks up fields by name. Leave non-objects to the full reader.
    if !line.trim_start().starts_with('{') {
        return None;
    }
    let head: JournalHead<'_> = serde_json::from_str(line).ok()?;
    Some((head.subject, head.ts))
}

/// The subject list already needs a header from each unrelated record.
/// Use it to skip building the full tree without scanning the raw JSON
/// again for quoted values and possible escapes.
fn other_subject_head<'a>(line: &'a str, requested: &str) -> Option<(&'a str, &'a str)> {
    let (subject, ts) = fast_head(line)?;
    let subject = subject?;
    (subject != requested).then_some((subject, ts.unwrap_or("")))
}

/// Recent dialogue turns for `subject`, oldest first, from the journal
/// (NAS copy when reachable, plus what is still in the local spool).
pub fn history(shared: &Shared, request: &Value) -> (u16, Value) {
    let Some(subject) = request_subject(request) else {
        return (400, json!({"error":"subject must be text"}));
    };
    let subject = subject.to_owned();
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
    // Reading the NAS must not hang this request on a sick mount. Only the
    // file bytes live inside the bounded call: lines are borrowed from them
    // below instead of copied into one `String` per journal record.
    let collected = crate::util::call_with_timeout(Duration::from_secs(8), move || {
        let mut texts: Vec<String> = Vec::new();
        let mut partial = false;
        for dir in nas_dir.into_iter().chain(std::iter::once(spool_dir)) {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                // A new node has no conversation directory yet.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            let mut files = Vec::new();
            for entry in entries {
                match entry {
                    Ok(entry) if entry.path().extension().is_some_and(|e| e == "jsonl") => {
                        files.push(entry.path());
                    }
                    Ok(_) => (),
                    Err(_) => partial = true,
                }
            }
            files.sort();
            // The last few days are enough for a conversation view.
            for file in files.iter().rev().take(4) {
                match std::fs::read_to_string(file) {
                    Ok(text) => texts.push(text),
                    Err(_) => partial = true,
                }
            }
        }
        (texts, partial)
    });
    let Some((collected, mut partial)) =
        collected.filter(|(texts, partial)| !partial || !texts.is_empty())
    else {
        return (503, json!({"error":"history_unavailable"}));
    };
    let all_subjects = matches!(subject.as_str(), "*" | "all");
    let mut parsed: Vec<Value> = Vec::new();
    // Discover all active subjects in the recent journal, newest turn first.
    let mut latest_by_subject: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    for text in &collected {
        for line in text.lines() {
            if !all_subjects && let Some((other, ts)) = other_subject_head(line, &subject) {
                note_latest_turn(&mut latest_by_subject, Some(other), ts);
                continue;
            }
            // Matching, wildcard and ambiguous records need full JSON semantics.
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                note_latest_turn(
                    &mut latest_by_subject,
                    v["subject"].as_str(),
                    v["ts"].as_str().unwrap_or(""),
                );
                parsed.push(v);
            } else if !line.trim().is_empty() {
                partial = true;
            }
        }
    }
    let mut subjects_with_ts: Vec<(String, String)> = latest_by_subject.into_iter().collect();
    subjects_with_ts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let subjects: Vec<String> = subjects_with_ts.into_iter().map(|(s, _)| s).collect();

    let mut seen = std::collections::HashSet::new();
    let all: Vec<Value> = parsed
        .drain(..)
        .filter(|v| all_subjects || v["subject"].as_str() == Some(subject.as_str()))
        .filter(|v| seen.insert(v["id"].as_str().unwrap_or("").to_owned()))
        .collect();
    // A `received` intake record with a matching outcome record is folded
    // into it; a `received` with no outcome stands on its own — the turn
    // died and this is the only trace that it was ever heard.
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
    (
        200,
        json!({"subject": subject, "subjects": subjects, "turns": turns, "partial":partial}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_requires_a_server_error_and_explicit_non_dispatch() {
        let not_sent = json!({"dispatched": false});
        assert!(retryable_before_dispatch(503, &not_sent));
        assert!(retryable_before_dispatch(504, &not_sent));
        for status in [200, 400, 409, 429, 600] {
            assert!(!retryable_before_dispatch(status, &not_sent));
        }
        for reply in [
            json!({"error": "timeout"}),
            json!({"dispatched": null}),
            json!({"dispatched": "false"}),
            json!({"dispatched": true}),
        ] {
            assert!(!retryable_before_dispatch(504, &reply));
        }
    }

    fn gate() -> &'static TurnGate {
        Box::leak(Box::new(TurnGate::new()))
    }

    /// Admit `subject` on a helper thread; the receiver fires once admitted
    /// and the slot is held until the returned sender is dropped.
    fn admit_async(
        gate: &'static TurnGate,
        subject: &str,
        max: usize,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (admitted_tx, admitted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let subject = subject.to_owned();
        std::thread::spawn(move || {
            let _slot = gate.admit(&subject, max);
            let _ = admitted_tx.send(());
            let _ = release_rx.recv();
        });
        (admitted_rx, release_tx)
    }

    const SOON: Duration = Duration::from_millis(200);

    #[test]
    fn different_subjects_run_together_up_to_the_limit() {
        let gate = gate();
        let (a, release_a) = admit_async(gate, "desktop", 2);
        let (b, _release_b) = admit_async(gate, "discord", 2);
        a.recv_timeout(SOON).expect("first admitted");
        b.recv_timeout(SOON)
            .expect("second runs alongside the first");
        let (c, _release_c) = admit_async(gate, "third", 2);
        assert!(c.recv_timeout(SOON).is_err(), "limit of 2 holds");
        drop(release_a);
        c.recv_timeout(SOON).expect("admitted once a slot frees");
    }

    #[test]
    fn the_same_subject_waits_without_blocking_others() {
        let gate = gate();
        let (first, release_first) = admit_async(gate, "eightman", 2);
        first.recv_timeout(SOON).expect("first admitted");
        let (second, _release_second) = admit_async(gate, "eightman", 2);
        assert!(second.recv_timeout(SOON).is_err(), "same subject waits");
        let (other, _release_other) = admit_async(gate, "someone-else", 2);
        other
            .recv_timeout(SOON)
            .expect("a waiting subject does not block another");
        drop(release_first);
        second.recv_timeout(SOON).expect("runs after the first");
    }

    #[test]
    fn subjects_are_restricted() {
        assert!(valid_subject("eightman"));
        assert!(valid_subject("a.b-c_d"));
        assert!(valid_subject("sister-mac"));
        assert!(!valid_subject(""));
        assert!(!valid_subject("all"));
        assert!(!valid_subject("*"));
        assert!(valid_subject(&"x".repeat(64)));
        assert!(!valid_subject(&"x".repeat(65)));
        assert!(!valid_subject("sister@mac"));
        assert!(!valid_subject("--dir"));
        assert!(!valid_subject("a b"));
    }

    #[test]
    fn fast_head_matches_value_field_access_or_defers() {
        let value_head = |line: &str| -> (Option<String>, Option<String>) {
            let v: Value = serde_json::from_str(line).expect("valid json");
            (
                v["subject"].as_str().map(str::to_owned),
                v["ts"].as_str().map(str::to_owned),
            )
        };
        let canonical = r#"{"kind":"received","subject":"mio","task_id":"t1","message":"hi","id":"pi-1","ts":"2026-11-01T00:00:00Z","node":"pi"}"#;
        assert_eq!(
            fast_head(canonical),
            Some((Some("mio"), Some("2026-11-01T00:00:00Z")))
        );
        // Escapes elsewhere in the line do not stop the reader …
        let escaped_body = r#"{"kind":"answered","subject":"desk.top","message":"line\nbreak \"quoted\"","id":"pi-2","ts":"2026-11-01T00:01:00Z","node":"pi"}"#;
        assert_eq!(
            fast_head(escaped_body),
            Some((Some("desk.top"), Some("2026-11-01T00:01:00Z")))
        );
        // … but any line it cannot vouch for is left to the full parse.
        for line in [
            // escaped subject value
            r#"{"kind":"received","subject":"m\u0069o","id":"pi-4","ts":"2026-11-01T00:03:00Z","node":"pi"}"#,
            // a positional array must not be interpreted as named fields
            r#"["mio","2026-11-01T00:00:00Z"]"#,
            // duplicate key
            r#"{"kind":"received","subject":"a","subject":"b","id":"pi-3","ts":"2026-11-01T00:02:00Z","node":"pi"}"#,
            // nested ts and no top-level one
            r#"{"kind":"received","subject":"mio","route":{"ts":"x"},"id":"pi-5","node":"pi"}"#,
            // non-string subject
            r#"{"kind":"received","subject":42,"id":"pi-6","ts":"2026-11-01T00:06:00Z","node":"pi"}"#,
            // reordered fields
            r#"{"subject":"mio","kind":"received","id":"pi-7","ts":"2026-11-01T00:07:00Z","node":"pi"}"#,
        ] {
            if let Some((subject, ts)) = fast_head(line) {
                assert_eq!(
                    (subject.map(str::to_owned), ts.map(str::to_owned)),
                    value_head(line),
                    "fast head disagreed on {line}"
                );
            }
        }
    }

    #[test]
    fn subject_prefilter_never_rejects_a_matching_line() {
        let lines = [
            r#"{"kind":"received","subject":"mio","id":"pi-1","ts":"2026-11-01T00:00:00Z","node":"pi"}"#,
            // the subject spelled with a `\u` escape
            r#"{"kind":"received","subject":"m\u0069o","id":"pi-2","ts":"2026-11-01T00:01:00Z","node":"pi"}"#,
            // the key itself can also contain a Unicode escape
            r#"{"subj\u0065ct":"mio","ts":"2026-11-01T00:00:00Z"}"#,
            // a quote inside the subject
            r#"{"kind":"received","subject":"odd\"quote","id":"pi-3","ts":"2026-11-01T00:02:00Z","node":"pi"}"#,
            // the subject only as message text
            r#"{"kind":"received","subject":"other","message":"\"subject\":\"mio\"","id":"pi-4","ts":"2026-11-01T00:03:00Z","node":"pi"}"#,
        ];
        for line in lines {
            let v: Value = serde_json::from_str(line).expect("valid json");
            let Some(subject) = v["subject"].as_str() else {
                continue;
            };
            assert!(
                other_subject_head(line, subject).is_none(),
                "prefilter would drop a line of subject {subject:?}"
            );
        }
        assert_eq!(
            other_subject_head(lines[0], "nobody"),
            Some(("mio", "2026-11-01T00:00:00Z"))
        );
        assert!(other_subject_head(r#"{"subject":"a","subject":"b"}"#, "b").is_none());
    }

    /// A resident whose `runtime_binary` is a shell script that speaks the
    /// `chat --quiet` protocol — a read loop emitting one JSON line per
    /// input line — so a turn runs end to end without a real runtime.
    #[cfg(unix)]
    fn shared_with_runtime(dir: &std::path::Path, script_body: &str) -> (Shared, DialogueConfig) {
        let rt = dir.join("rt");
        std::fs::create_dir_all(&rt).expect("rt dir");
        std::fs::write(rt.join("kamimusuhi.sqlite"), b"").expect("db marker");
        let bin = dir.join("fake-runtime");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\nwhile IFS= read -r line; do\n{script_body}\ndone\n"),
        )
        .expect("script");
        let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        let config: crate::config::Config = serde_json::from_value(json!({
            "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
            "paths": {"root": dir},
            "dialogue": {"runtime_binary": bin, "dir": rt, "timeout_secs": 5},
        }))
        .expect("config");
        config.validate().expect("valid");
        let spool = crate::spool::Spool::new(dir.join("spool"), "pi").expect("spool");
        let shared = Shared::new(config, spool, 1, None);
        let dialogue = shared.config.dialogue.clone().expect("dialogue");
        (shared, dialogue)
    }

    /// The dialogue journal records for one subject, in file order.
    #[cfg(unix)]
    fn journal_records(shared: &Shared) -> Vec<Value> {
        let path = shared
            .spool
            .root()
            .join("conversations/dialogue/pi")
            .join(format!(
                "{}.jsonl",
                crate::util::utc_date(crate::util::unix_now())
            ));
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn invalid_subject_or_failed_intake_never_starts_a_host() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, config) = shared_with_runtime(dir.path(), "exit 2");
        for invalid in [json!(null), json!(false), json!([{}])] {
            assert_eq!(history(&shared, &invalid).0, 400);
        }
        for request in [
            json!({"subject":"all", "message":"hello"}),
            json!({"subject":"*", "message":"hello"}),
            json!({"message":"あ".repeat(MAX_MESSAGE_BYTES / 3 + 1)}),
        ] {
            assert_eq!(talk(&shared, &config, &request).0, 400);
        }
        for subject in [json!(null), json!(12), json!(["alice"])] {
            let request = json!({"subject":subject, "message":"hello"});
            assert_eq!(talk(&shared, &config, &request).0, 400);
            assert_eq!(history(&shared, &request).0, 400);
        }
        std::fs::write(shared.spool.root().join("conversations"), "blocked").unwrap();
        assert_eq!(history(&shared, &json!({})).0, 503);
        let (code, response) = talk(&shared, &config, &json!({"message":"hello"}));
        assert_eq!(code, 503);
        assert_eq!(response["dispatched"], false);
        assert_eq!(shared.dialogue_hosts.total_spawns(), 0);
        assert_eq!(
            shared
                .tasks
                .get(response["task_id"].as_str().unwrap())
                .unwrap()
                .status,
            crate::tasks::TaskStatus::Failed
        );
    }

    #[cfg(unix)]
    #[test]
    fn history_distinguishes_new_partial_and_unreadable_journals() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, _) = shared_with_runtime(dir.path(), "exit 2");
        let request = json!({"subject":"test"});
        let (code, empty) = history(&shared, &request);
        assert_eq!(code, 200);
        assert_eq!(empty["turns"], json!([]));
        assert_eq!(empty["partial"], false);
        let folder = shared.spool.root().join("conversations/dialogue/pi");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("unreadable.jsonl"), [0xff]).unwrap();
        assert_eq!(history(&shared, &request).0, 503);
        shared
            .spool
            .append_sync(
                "conversations/dialogue",
                json!({
                    "kind":"answered","subject":"test","task_id":"one","response":"saved"
                }),
            )
            .unwrap();
        let (code, body) = history(&shared, &request);
        assert_eq!(code, 200);
        assert_eq!(body["turns"][0]["response"], "saved");
        assert_eq!(body["partial"], true);
    }

    #[cfg(unix)]
    #[test]
    fn invalid_answer_or_operator_diagnostic_is_never_reported_as_success() {
        for script in [
            "printf '%s\\n' '{\"response\":\"  \"}'",
            "printf '%s\\n' '{\"error\":\"private fixture\"}'",
            "echo 'private fixture' >&2\nexit 1",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (shared, config) = shared_with_runtime(dir.path(), script);
            let (code, reply) = talk(&shared, &config, &json!({"message":"hello"}));
            assert_eq!(code, 502);
            let records = journal_records(&shared);
            assert_eq!(records.len(), 2);
            assert_eq!(records[1]["kind"], "failed");
            assert_eq!(reply["task_id"], records[1]["task_id"]);
            assert!(!reply.to_string().contains("private fixture"));
            assert!(!records[1].to_string().contains("private fixture"));
            assert_eq!(shared.dialogue_hosts.total_spawns(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn journal_fault_after_generation_preserves_the_reply_and_requires_review() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, config) = shared_with_runtime(
            dir.path(),
            r#"cd "$(dirname "$0")/spool" || exit 1
mv conversations intake || exit 1
echo blocked > conversations
echo '{"response":"already generated"}'"#,
        );
        let (code, reply) = talk(&shared, &config, &json!({"message":"hello"}));
        assert_eq!(code, 200);
        assert_eq!(reply["history_saved"], false);
        assert_eq!(reply["response"], "already generated");
        let task = shared
            .tasks
            .get(reply["task_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(task.status, crate::tasks::TaskStatus::AwaitingOperator);
        assert_eq!(shared.dialogue_hosts.total_spawns(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_successful_turn_journals_intake_then_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (shared, cfg) = shared_with_runtime(
            dir.path(),
            "printf '%s\\n' '{\"response\":\"pong\",\"turn_id\":\"t1\",\"session_id\":\"s1\",\"individual_id\":\"mio\"}'",
        );
        let (status, body) = talk(&shared, &cfg, &json!({"subject": "t", "message": "ping"}));
        assert_eq!(status, 200, "{body}");
        let records = journal_records(&shared);
        assert_eq!(records.len(), 2, "{records:?}");
        assert_eq!(records[0]["kind"], json!("received"));
        assert_eq!(records[1]["kind"], json!("answered"));
        assert_eq!(records[0]["task_id"], records[1]["task_id"]);
        // History folds intake into its outcome.
        let (_, body) = history(&shared, &json!({"subject": "t"}));
        let turns = body["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["kind"], json!("answered"));
        assert_eq!(turns[0]["response"], json!("pong"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_turn_still_leaves_the_received_message() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (shared, cfg) = shared_with_runtime(dir.path(), "echo broken >&2\nexit 1");
        let (status, _) = talk(&shared, &cfg, &json!({"subject": "t", "message": "ping"}));
        assert_eq!(status, 502);
        let records = journal_records(&shared);
        assert_eq!(records.len(), 2, "{records:?}");
        assert_eq!(records[0]["kind"], json!("received"));
        assert_eq!(records[0]["message"], json!("ping"));
        assert_eq!(records[1]["kind"], json!("failed"));
        assert_eq!(records[1]["error"], json!("generation_failed"));
        // History shows the heard-but-unanswered message.
        let (_, body) = history(&shared, &json!({"subject": "t"}));
        let turns = body["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["kind"], json!("failed"));
        assert_eq!(turns[0]["message"], json!("ping"));
        assert!(turns[0]["response"].is_null());
    }

    /// Two turns on one subject reuse the same host process — the second
    /// turn does not pay process spawn, and one spawn happens in total.
    #[cfg(unix)]
    #[test]
    fn consecutive_turns_reuse_the_subjects_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (shared, cfg) = shared_with_runtime(
            dir.path(),
            "printf '%s\\n' '{\"response\":\"pong\",\"session_id\":\"s1\"}'",
        );
        let (s1, _) = talk(&shared, &cfg, &json!({"subject": "t", "message": "one"}));
        let (s2, _) = talk(&shared, &cfg, &json!({"subject": "t", "message": "two"}));
        assert_eq!(s1, 200);
        assert_eq!(s2, 200);
        assert_eq!(
            shared.dialogue_hosts.total_spawns(),
            1,
            "second turn reused the warm host"
        );
        assert_eq!(shared.dialogue_hosts.host_count(), 1);
        // A different subject gets its own host, not s1's.
        let (s3, _) = talk(&shared, &cfg, &json!({"subject": "u", "message": "hi"}));
        assert_eq!(s3, 200);
        assert_eq!(shared.dialogue_hosts.total_spawns(), 2);
        assert_eq!(shared.dialogue_hosts.host_count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn history_discovers_subjects_and_supports_wildcard_query() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (shared, cfg) = shared_with_runtime(
            dir.path(),
            "printf '%s\\n' '{\"response\":\"pong\",\"session_id\":\"s1\"}'",
        );
        let (s1, _) = talk(
            &shared,
            &cfg,
            &json!({"subject": "eightman", "message": "hello"}),
        );
        let (s2, _) = talk(
            &shared,
            &cfg,
            &json!({"subject": "slack-u123", "message": "from slack"}),
        );
        assert_eq!(s1, 200);
        assert_eq!(s2, 200);

        let (_, scoped) = history(&shared, &json!({"subject": "eightman"}));
        let subjects = scoped["subjects"].as_array().expect("subjects");
        assert!(subjects.contains(&json!("eightman")));
        assert!(subjects.contains(&json!("slack-u123")));
        let scoped_turns = scoped["turns"].as_array().expect("turns");
        assert_eq!(scoped_turns.len(), 1);
        assert_eq!(scoped_turns[0]["subject"], json!("eightman"));

        let (_, all) = history(&shared, &json!({"subject": "*"}));
        let all_turns = all["turns"].as_array().expect("turns");
        assert_eq!(all_turns.len(), 2);
        assert!(all_turns.iter().any(|t| t["subject"] == json!("eightman")));
        assert!(
            all_turns
                .iter()
                .any(|t| t["subject"] == json!("slack-u123"))
        );
    }
}

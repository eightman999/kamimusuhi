//! Remote client side: node discovery, token lookup and the `chat` REPL.

use std::io::{BufRead, Write};
use std::time::Duration;

use kamimusuhi_resource_http::{Endpoint, Header, TrustAnchors, http};
use serde_json::{Value, json};

use crate::probes::{describe, get_json};

/// Site-local list of resident URLs, one per line, probed concurrently when
/// neither `--url` nor `$KAMIMUSUHI_URL` is given. Kept outside the
/// repository so host addresses are never committed.
pub fn nodes_file() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config/kamimusuhi/nodes"))
}

/// `$KAMIMUSUHI_NODE_TOKEN`, else `~/.config/kamimusuhi/node_token`.
pub fn token() -> Option<String> {
    // The isolated local demo must never probe an existing node's credentials.
    if std::env::var("KAMIMUSUHI_NO_CLIENT_CREDENTIALS").as_deref() == Ok("1") {
        return None;
    }
    if let Ok(t) = std::env::var("KAMIMUSUHI_NODE_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_owned());
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = std::path::Path::new(&home).join(".config/kamimusuhi/node_token");
        if let Some(t) = std::fs::read_to_string(path)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
        {
            return Some(t);
        }
    }
    // On a node, the service user can read its own secrets file.
    std::fs::read_to_string("/srv/kamimusuhi/config/secrets.env")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("KAMIMUSUHI_NODE_TOKEN="))
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

pub fn history_full(
    url: &str,
    token: Option<&str>,
    subject: &str,
    limit: u64,
) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/kamimusuhi/history")?;
    let body = json!({"subject": subject, "limit": limit});
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(15),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if !response.is_success() {
        return Err(format!("HTTP {}", response.status));
    }
    if !value["turns"].is_array()
        || value
            .get("subject")
            .is_some_and(|s| s.as_str() != Some(subject))
    {
        return Err("invalid dialogue history".to_owned());
    }
    Ok(value)
}

pub fn history(
    url: &str,
    token: Option<&str>,
    subject: &str,
    limit: u64,
) -> Result<Vec<Value>, String> {
    let value = history_full(url, token, subject, limit)?;
    Ok(value["turns"].as_array().cloned().unwrap_or_default())
}

pub fn memory(
    url: &str,
    token: Option<&str>,
    subject: Option<&str>,
    limit: u64,
) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/kamimusuhi/memory")?;
    let body = match subject {
        Some(subject) => json!({"subject": subject, "limit": limit}),
        None => json!({"limit": limit}),
    };
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(45),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

pub fn self_notes(url: &str, token: Option<&str>, limit: u64) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/kamimusuhi/self_notes")?;
    let body = json!({"limit": limit});
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(15),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

pub fn tools(url: &str, token: Option<&str>) -> Result<Value, String> {
    get_json(url, "/v1/tools", &auth(token), Duration::from_secs(20))
}

pub fn tasks(url: &str, token: Option<&str>) -> Result<Vec<Value>, String> {
    let v = get_json(url, "/v1/tasks", &auth(token), Duration::from_secs(10))?;
    Ok(v["tasks"].as_array().cloned().unwrap_or_default())
}

pub fn task_action(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/tasks")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(15),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

pub fn approvals(url: &str, token: Option<&str>) -> Result<Vec<Value>, String> {
    let v = get_json(url, "/v1/approvals", &auth(token), Duration::from_secs(10))?;
    v["approvals"]
        .as_array()
        .cloned()
        .ok_or_else(|| "invalid approvals response".to_owned())
}

/// Submit a typed node task (`POST /task`) — the light/heavy delegation
/// entry point. `wait_ms` in the body long-polls for a settled result.
pub fn submit_task(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/task")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        // Bounded a little past the protocol's long-poll cap so a waiting
        // submit never hangs forever on a wedged receiver.
        Duration::from_secs(70),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// `GET /task/<id>` — the task record, including its result when settled.
pub fn task_record(url: &str, token: Option<&str>, task_id: &str) -> Result<Value, String> {
    get_json(
        url,
        &format!("/task/{task_id}"),
        &auth(token),
        Duration::from_secs(15),
    )
}

/// `POST /v1/delegations` — operator actions on the node-task queue.
pub fn delegations(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/delegations")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(15),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

pub fn decide(url: &str, token: Option<&str>, id: &str, approve: bool) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/approvals/decide")?;
    let body = json!({"id": id, "decision": if approve { "approve" } else { "reject" }});
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(300),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// Print an approval decision result for a human.
pub fn print_decision(reply: &Value) {
    let ok = reply["ok"].as_bool().unwrap_or(false);
    println!(
        "{} state={}",
        if ok { "✔" } else { "✘" },
        reply["state"]
            .as_str()
            .or_else(|| reply["approval"]["state"].as_str())
            .unwrap_or("?")
    );
    if let Some(text) = reply["result"]["text"].as_str().filter(|t| !t.is_empty()) {
        println!("  {}", text.chars().take(400).collect::<String>());
    }
    if let Some(err) = reply["result"].get("error") {
        println!("  error: {err}");
    }
    if let Some(hook) = reply["result"].get("after_approved") {
        println!(
            "  after_approved: ok={} {}",
            hook["ok"],
            hook["stdout"]
                .as_array()
                .and_then(|l| l.first())
                .and_then(Value::as_str)
                .unwrap_or("")
        );
    }
}

fn pending(url: &str, token: Option<&str>) -> Result<Vec<Value>, String> {
    Ok(approvals(url, token)?
        .into_iter()
        .filter(|a| a["state"] == "pending")
        .collect())
}

/// Optional Cloudflare Access Service Token headers, read from
/// `$CF_ACCESS_CLIENT_ID` / `$CF_ACCESS_CLIENT_SECRET` or
/// `~/.config/kamimusuhi/cf_access` (`KEY=VALUE` lines).
pub fn cf_access_headers() -> Vec<Header> {
    if std::env::var("KAMIMUSUHI_NO_CLIENT_CREDENTIALS").as_deref() == Ok("1") {
        return Vec::new();
    }
    let env_pair = (
        std::env::var("CF_ACCESS_CLIENT_ID")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty()),
        std::env::var("CF_ACCESS_CLIENT_SECRET")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty()),
    );
    let (id, secret) = match env_pair {
        (Some(id), Some(secret)) => (Some(id), Some(secret)),
        _ => {
            let mut file_id = None;
            let mut file_secret = None;
            if let Some(home) = std::env::var_os("HOME") {
                let path = std::path::Path::new(&home).join(".config/kamimusuhi/cf_access");
                if let Ok(text) = std::fs::read_to_string(path) {
                    for line in text.lines() {
                        let line = line.trim();
                        if line.is_empty() || line.starts_with('#') {
                            continue;
                        }
                        if let Some(v) = line.strip_prefix("CF_ACCESS_CLIENT_ID=") {
                            let v = v.trim();
                            if !v.is_empty() {
                                file_id = Some(v.to_owned());
                            }
                        } else if let Some(v) = line.strip_prefix("CF_ACCESS_CLIENT_SECRET=") {
                            let v = v.trim();
                            if !v.is_empty() {
                                file_secret = Some(v.to_owned());
                            }
                        }
                    }
                }
            }
            (file_id, file_secret)
        }
    };
    match (id, secret) {
        (Some(id), Some(secret)) => vec![
            Header {
                name: "CF-Access-Client-Id".to_owned(),
                value: id,
            },
            Header {
                name: "CF-Access-Client-Secret".to_owned(),
                value: secret,
            },
        ],
        _ => Vec::new(),
    }
}

pub fn auth(token: Option<&str>) -> Vec<Header> {
    let mut headers = cf_access_headers();
    if let Some(t) = token {
        headers.push(Header {
            name: "Authorization".to_owned(),
            value: format!("Bearer {t}"),
        });
    }
    headers
}

/// Fastest healthy candidate whose `/health` answers.
///
/// Probes all candidates concurrently (e.g. Cloudflare `https://mio.furinlab.com`
/// alongside LAN and Tailnet auxiliary routes). Once the first healthy URL
/// answers, waits up to 150 ms for a faster route to finish, then returns the
/// lowest-latency healthy URL.
pub fn discover(candidates: &[String]) -> Result<String, String> {
    if candidates.is_empty() {
        return Err(
            "no resident URL: pass --url, set KAMIMUSUHI_URL or list URLs in ~/.config/kamimusuhi/nodes"
                .to_owned(),
        );
    }
    let headers = cf_access_headers();
    if candidates.len() == 1 {
        let url = &candidates[0];
        return match get_json(url, "/health", &headers, Duration::from_secs(3)) {
            Ok(_) => Ok(url.clone()),
            Err(e) => Err(format!("no resident reachable ({url}: {e})")),
        };
    }

    let (tx, rx) = std::sync::mpsc::channel::<(String, Result<(), String>, u128)>();
    for url in candidates {
        let tx = tx.clone();
        let url = url.clone();
        let headers = headers.clone();
        let _ = std::thread::Builder::new()
            .name("kamimusuhi-discover".to_owned())
            .spawn(move || {
                let started = std::time::Instant::now();
                let res = get_json(&url, "/health", &headers, Duration::from_secs(3)).map(|_| ());
                let ms = started.elapsed().as_millis();
                let _ = tx.send((url, res, ms));
            });
    }
    drop(tx);

    let mut best: Option<(String, u128)> = None;
    let mut errors = Vec::new();
    let mut grace_deadline: Option<std::time::Instant> = None;

    for _ in 0..candidates.len() {
        let msg = match grace_deadline {
            Some(deadline) => {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                match rx.recv_timeout(rem) {
                    Ok(m) => m,
                    Err(_) => break,
                }
            }
            None => match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        let (url, res, ms) = msg;
        match res {
            Ok(()) => {
                if grace_deadline.is_none() {
                    grace_deadline = Some(std::time::Instant::now() + Duration::from_millis(150));
                }
                if best.as_ref().is_none_or(|(_, best_ms)| ms < *best_ms) {
                    best = Some((url, ms));
                }
            }
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }

    best.map(|(url, _)| url)
        .ok_or_else(|| format!("no resident reachable ({})", errors.join("; ")))
}

pub fn candidates(explicit: Option<&str>) -> Vec<String> {
    if let Some(url) = explicit {
        return vec![url.to_owned()];
    }
    if let Ok(list) = std::env::var("KAMIMUSUHI_URL") {
        let urls: Vec<String> = list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !urls.is_empty() {
            return urls;
        }
    }
    nodes_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A failed request may already have reached the individual. Keep the
/// correlation ID and explicit dispatch information, never the raw error
/// text or the host's private diagnostics.
#[derive(Debug, serde::Serialize)]
pub struct TalkFailure {
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dispatched: Option<bool>,
}

fn receipt_id(value: &Value) -> Option<&str> {
    value["task_id"].as_str().filter(|id| {
        let Some(rest) = id.strip_prefix('t') else {
            return false;
        };
        let digits = rest.trim_end_matches('x');
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()) && id.len() <= 128
    })
}

impl TalkFailure {
    fn local(error: &'static str) -> Self {
        Self {
            error,
            http_status: None,
            task_id: None,
            dispatched: Some(false),
        }
    }

    fn response(status: u16, body: &Value) -> Self {
        let error = match body["error"].as_str() {
            Some("intake_unavailable") => "intake_unavailable",
            Some("host_unavailable") => "host_unavailable",
            Some("identity_review_required") => "identity_review_required",
            Some("timeout") => "timeout",
            Some("gate_refused") => "gate_refused",
            Some("generation_failed") => "generation_failed",
            Some("invalid_response") => "invalid_response",
            _ if status == 401 => "unauthorized",
            _ if status == 404 => "dialogue_unavailable",
            _ if (200..300).contains(&status) => "invalid_response",
            _ => "request_failed",
        };
        Self {
            error,
            http_status: Some(status),
            task_id: receipt_id(body).map(str::to_owned),
            dispatched: body["dispatched"].as_bool(),
        }
    }
}

impl std::fmt::Display for TalkFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "talk failed ({})", self.error)?;
        if let Some(status) = self.http_status {
            write!(f, " HTTP {status}")?;
        }
        if let Some(id) = &self.task_id {
            write!(f, " task_id={id}")?;
        }
        if self.dispatched == Some(false) {
            write!(f, " (not dispatched)")?;
        }
        write!(f, ". Check doctor, status and history before retrying.")
    }
}

pub fn warn_if_unsaved(reply: &Value) {
    if reply["history_saved"] == false {
        eprintln!(
            "Warning: reply received but the dialogue journal was not saved. Keep this reply and review task {} before retrying.",
            receipt_id(reply).unwrap_or("(unknown)")
        );
    }
}

pub fn talk(url: &str, token: Option<&str>, subject: &str, message: &str) -> Result<Value, String> {
    talk_with_receipt(url, token, subject, message).map_err(|e| e.to_string())
}

pub fn talk_with_receipt(
    url: &str,
    token: Option<&str>,
    subject: &str,
    message: &str,
) -> Result<Value, TalkFailure> {
    if !crate::dialogue::valid_subject(subject) {
        return Err(TalkFailure::local("invalid_subject"));
    }
    if message.trim().is_empty() || message.len() > crate::dialogue::MAX_MESSAGE_BYTES {
        return Err(TalkFailure::local("invalid_message"));
    }
    let endpoint = Endpoint::parse(url, "/v1/kamimusuhi/talk")
        .map_err(|_| TalkFailure::local("invalid_endpoint"))?;
    let body = json!({"subject": subject, "message": message});
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(900),
        &TrustAnchors::Webpki,
    )
    .map_err(|_| TalkFailure {
        error: "transport_error",
        http_status: None,
        task_id: None,
        dispatched: None,
    })?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if !response.is_success()
        || value["response"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        || value
            .get("subject")
            .is_some_and(|s| s.as_str() != Some(subject))
    {
        return Err(TalkFailure::response(response.status, &value));
    }
    Ok(value)
}

pub fn library(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/library")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(120),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// `POST /v1/commitments` (commitment engine).
pub fn commitments(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/commitments")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(60),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// `POST /v1/agents` (task plane).
pub fn agents(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/agents")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(60),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// `POST /v1/intercom` (sister-to-sister messaging between peer individuals).
pub fn intercom(url: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
    let endpoint = Endpoint::parse(url, "/v1/intercom")?;
    let response = http::post_json(
        &endpoint,
        &body.to_string(),
        &auth(token),
        Duration::from_secs(60),
        &TrustAnchors::Webpki,
    )
    .map_err(|e| describe(&e))?;
    let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
    if response.is_success() {
        Ok(value)
    } else {
        Err(format!("HTTP {}: {value}", response.status))
    }
}

/// Interactive loop: one line in, one reply out. `/quit` or EOF ends it.
pub fn repl(url: &str, token: Option<&str>, subject: &str) -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    eprintln!(
        "Kamimusuhi @ {url} / subject={subject}  (/quit 終了, /status 状態, /approvals 承認待ち, /approve <id>, /reject <id>)"
    );
    let mut announced: std::collections::HashSet<String> = pending(url, token)
        .unwrap_or_default()
        .iter()
        .filter_map(|a| a["id"].as_str().map(str::to_owned))
        .collect();
    loop {
        let _ = write!(out, "\nあなた> ");
        let _ = out.flush();
        let mut line = String::new();
        if stdin
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            break;
        }
        let line = line.trim();
        match line {
            "" => continue,
            "/quit" | "/exit" => break,
            "/approvals" => {
                let Ok(list) = pending(url, token) else {
                    eprintln!("承認一覧を取得できません。接続と認証を確認してください。");
                    continue;
                };
                if list.is_empty() {
                    println!("承認待ちはありません。");
                }
                for a in &list {
                    println!("  {}", crate::status::describe_approval(a));
                }
                continue;
            }
            cmd if cmd.starts_with("/approve ") || cmd.starts_with("/reject ") => {
                let approve = cmd.starts_with("/approve ");
                let mut words = cmd.split_whitespace().skip(1);
                let Some(id) = words.next().filter(|_| words.next().is_none()) else {
                    eprintln!("承認 ID を一つだけ指定してください。");
                    continue;
                };
                match decide(url, token, id, approve) {
                    Ok(reply) => print_decision(&reply),
                    Err(e) => eprintln!("エラー: {e}"),
                }
                continue;
            }
            "/status" => {
                match crate::status::fetch(url, token) {
                    Ok(doc) => print!("{}", crate::status::render(&doc).0),
                    Err(e) => eprintln!("status: {e}"),
                }
                continue;
            }
            _ => {}
        }
        match talk(url, token, subject, line) {
            Ok(reply) => {
                println!(
                    "澪> {}",
                    reply.get("response").and_then(Value::as_str).unwrap_or("")
                );
                eprintln!(
                    "  [{}ms via {}]",
                    reply.get("latency_ms").map_or(Value::Null, Clone::clone),
                    reply["route"]["tier"].as_str().unwrap_or("?")
                );
                warn_if_unsaved(&reply);
            }
            Err(e) => eprintln!("エラー: {e}"),
        }
        // Surface approval requests this turn created.
        let Ok(list) = pending(url, token) else {
            eprintln!("承認一覧を更新できませんでした。");
            continue;
        };
        for a in list {
            let id = a["id"].as_str().unwrap_or("").to_owned();
            if announced.insert(id.clone()) {
                println!("  ⚠ 承認待ち: {}", crate::status::describe_approval(&a));
                println!("    → /approve {id}  または  /reject {id}");
            }
        }
    }
    Ok(())
}

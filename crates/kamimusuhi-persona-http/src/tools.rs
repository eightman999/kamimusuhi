//! Tool calling against an MCP-like tool server (the resident's
//! `/v1/tools` surface).
//!
//! The model may request tools; this module executes them and returns the
//! results as `tool` messages. What a tool returns is external material: it
//! is recorded in [`ToolCallRecord`]s for the host to audit and is never the
//! expression itself, never evidence of the individual's experience, and
//! never mutation authority. Tool permissions and approvals belong to the
//! resident; the client additionally applies its configured allowlist.

use std::time::{Duration, Instant};

use kamimusuhi_core::persona::ToolCallRecord;
use kamimusuhi_resource_http::http::{Endpoint, Header, get_json, post_json};
use kamimusuhi_resource_http::tls::TrustAnchors;
use serde_json::{Value, json};

/// Where tools come from and how far a turn may use them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolServerConfig {
    /// Base URL of the tool server, e.g. `http://127.0.0.1:7860` (the
    /// server exposes `/v1/tools` and `/v1/tools/call`).
    pub base_url: String,
    /// Environment variable holding the bearer token, never the token.
    pub auth_env: Option<String>,
    /// Model round-trips that may request tools before a final answer.
    pub max_rounds: u32,
    /// Per tool-server request.
    pub timeout_ms: u64,
    /// Tool names offered to the model. Empty offers every tool. An entry
    /// ending in `*` matches by prefix (`mcp__context7__*`).
    pub allowed: Vec<String>,
    /// Which allowed tools are offered from the first round (the rest are
    /// discoverable through [`TOOL_CATALOG`] / [`TOOL_ENABLE`]). `None`
    /// offers the server's built-in tools upfront and makes MCP tools
    /// (`mcp__*`) discoverable; patterns follow the `allowed` syntax, and
    /// `["*"]` offers everything upfront.
    pub core: Option<Vec<String>>,
}

/// Whether `name` is admitted by `allowed` (empty admits everything).
pub fn is_allowed(allowed: &[String], name: &str) -> bool {
    allowed.is_empty()
        || allowed.iter().any(|a| match a.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => a == name,
        })
}

/// Synthetic tool: list the discoverable tools (name + short description).
pub const TOOL_CATALOG: &str = "tool_catalog";
/// Synthetic tool: add discoverable tools' full definitions to this turn.
pub const TOOL_ENABLE: &str = "tool_enable";

/// Task-plane tool that hands work to an outside agent and returns at once.
pub const TASK_DELEGATE: &str = "task_delegate";

/// Whether a task was delegated (or continued) successfully in `records`.
pub fn delegated(records: &[ToolCallRecord]) -> bool {
    records
        .iter()
        .any(|r| r.ok && matches!(r.name.as_str(), TASK_DELEGATE | "task_continue"))
}

/// Whether the latest substantive call left a delegated task failed.
/// Discovery does not resolve that failure; a subsequent direct operation
/// does. Do not replay external work automatically or override cancellation.
pub fn unrecovered_delegation_failure(records: &[ToolCallRecord]) -> bool {
    let Some(record) = records
        .iter()
        .rev()
        .find(|r| !matches!(r.name.as_str(), TOOL_CATALOG | TOOL_ENABLE))
    else {
        return false;
    };
    match record.name.as_str() {
        TASK_DELEGATE | "task_continue" => !record.ok,
        "task_status" => record.ok && record.result["status"] == "failed",
        _ => false,
    }
}

/// Longest tool description sent to the model, in characters.
pub const TOOL_DESCRIPTION_CHARS: usize = 800;
/// Longest parameter description sent to the model, in characters.
pub const PARAMETER_DESCRIPTION_CHARS: usize = 500;
/// Longest description in a catalog entry.
const CATALOG_DESCRIPTION_CHARS: usize = 200;

/// Schema keys that carry no meaning for calling the tool.
const DROPPED_SCHEMA_KEYS: [&str; 6] = [
    "title",
    "examples",
    "additionalProperties",
    "$schema",
    "$id",
    "deprecated",
];

/// Maps whose keys are property names, not schema keywords.
const SCHEMA_NAME_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn compact_schema(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            for key in DROPPED_SCHEMA_KEYS {
                map.remove(key);
            }
            for (key, value) in map.iter_mut() {
                if key == "description" {
                    if let Value::String(text) = value {
                        *text = clip(text, PARAMETER_DESCRIPTION_CHARS);
                    }
                } else if SCHEMA_NAME_MAPS.contains(&key.as_str()) {
                    if let Value::Object(named) = value {
                        for (_, inner) in named.iter_mut() {
                            compact_schema(inner);
                        }
                    }
                } else if key != "enum" && key != "required" && key != "type" {
                    compact_schema(value);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                compact_schema(item);
            }
        }
        _ => {}
    }
}

/// A definition with descriptions clipped and schema decoration removed.
/// Names, types, `required`, `enum` and `properties` are untouched.
pub fn compact_definition(definition: &Value) -> Value {
    let mut compact = definition.clone();
    if let Some(function) = compact.get_mut("function").and_then(Value::as_object_mut) {
        if let Some(Value::String(text)) = function.get_mut("description") {
            *text = clip(text, TOOL_DESCRIPTION_CHARS);
        }
        if let Some(parameters) = function.get_mut("parameters") {
            compact_schema(parameters);
        }
    }
    compact
}

fn definition_name(definition: &Value) -> &str {
    definition["function"]["name"].as_str().unwrap_or("")
}

/// What one turn may offer: the upfront `core` set and the `discoverable`
/// rest, both compacted, deduplicated and sorted by name so an unchanged
/// server yields a byte-identical prompt prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOffer {
    pub core: Vec<Value>,
    pub discoverable: Vec<Value>,
}

impl ToolOffer {
    pub fn is_empty(&self) -> bool {
        self.core.is_empty() && self.discoverable.is_empty()
    }

    /// The synthetic discovery tools, present only when there is something
    /// to discover.
    pub fn discovery_definitions(&self) -> Vec<Value> {
        if self.discoverable.is_empty() {
            return Vec::new();
        }
        vec![
            json!({"type": "function", "function": {
                "name": TOOL_CATALOG,
                "description": format!(
                    "ここに出ていない外部ツール（{}件）の名前と説明を一覧する。queryで絞り込める。",
                    self.discoverable.len()),
                "parameters": {"type": "object", "properties": {
                    "query": {"type": "string", "description": "名前・説明に含まれる語（省略可）"}}}}}),
            json!({"type": "function", "function": {
                "name": TOOL_ENABLE,
                "description": "tool_catalogで見つけた外部ツールを有効化し、次の応答から呼べるようにする。",
                "parameters": {"type": "object", "required": ["names"], "properties": {
                    "names": {"type": "array", "items": {"type": "string"},
                              "description": "有効化するツール名"}}}}}),
        ]
    }

    /// Whether `name` is offered from the first round.
    pub fn offers(&self, name: &str) -> bool {
        self.core.iter().any(|d| d["function"]["name"] == name)
    }

    /// Tools offered from the first round.
    pub fn initial_definitions(&self) -> Vec<Value> {
        let mut offered = self.core.clone();
        offered.extend(self.discovery_definitions());
        offered
    }

    /// Catalog entries, optionally filtered by a case-insensitive substring.
    pub fn catalog(&self, query: Option<&str>) -> Value {
        let query = query
            .map(str::to_lowercase)
            .filter(|q| !q.trim().is_empty());
        let entries: Vec<Value> = self
            .discoverable
            .iter()
            .filter(|definition| {
                query.as_ref().is_none_or(|q| {
                    definition_name(definition).to_lowercase().contains(q)
                        || definition["function"]["description"]
                            .as_str()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(q)
                })
            })
            .map(|definition| {
                json!({
                    "name": definition_name(definition),
                    "description": clip(
                        definition["function"]["description"].as_str().unwrap_or(""),
                        CATALOG_DESCRIPTION_CHARS),
                })
            })
            .collect();
        json!({"tools": entries, "hint": format!("使うツールは {TOOL_ENABLE} で有効化してから呼ぶ")})
    }

    /// Definitions for `names`, and the names that are not discoverable.
    pub fn enable(&self, names: &[String]) -> (Vec<Value>, Vec<String>) {
        let mut found = Vec::new();
        let mut unknown = Vec::new();
        for name in names {
            match self
                .discoverable
                .iter()
                .find(|definition| definition_name(definition) == name)
            {
                Some(definition) => found.push(definition.clone()),
                None => unknown.push(name.clone()),
            }
        }
        (found, unknown)
    }
}

/// The record for a `tool_catalog` call. Handled by the host, never sent to
/// the tool server.
pub fn catalog_record(
    offer: &ToolOffer,
    call_id: Option<String>,
    arguments: &Value,
) -> ToolCallRecord {
    let started = Instant::now();
    let arguments = parse_arguments(arguments);
    let result = offer.catalog(arguments["query"].as_str());
    ToolCallRecord {
        call_id,
        name: TOOL_CATALOG.to_owned(),
        arguments,
        ok: true,
        result,
        latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// The record for a `tool_enable` call plus the definitions to add to the
/// offered set.
pub fn enable_record(
    offer: &ToolOffer,
    call_id: Option<String>,
    arguments: &Value,
) -> (ToolCallRecord, Vec<Value>) {
    let started = Instant::now();
    let arguments = parse_arguments(arguments);
    let names: Vec<String> = arguments["names"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let (definitions, unknown) = offer.enable(&names);
    let enabled: Vec<&str> = definitions.iter().map(definition_name).collect();
    let ok = !enabled.is_empty();
    let result = json!({"enabled": enabled, "unknown": unknown});
    (
        ToolCallRecord {
            call_id,
            name: TOOL_ENABLE.to_owned(),
            arguments,
            ok,
            result,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        },
        definitions,
    )
}

/// Arguments as the model supplied them: a JSON string is decoded when it
/// parses, anything else is kept as is.
fn parse_arguments(raw: &Value) -> Value {
    match raw {
        Value::String(text) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        other => other.clone(),
    }
}

impl ToolServerConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            auth_env: None,
            max_rounds: 8,
            timeout_ms: 180_000,
            allowed: Vec::new(),
            core: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.max_rounds == 0 || self.max_rounds > 48 {
            return Err("tools.max_rounds must be 1..=48".to_owned());
        }
        if self.timeout_ms == 0 {
            return Err("tools.timeout_ms is zero".to_owned());
        }
        Endpoint::parse(&self.base_url, "/v1/tools").map(|_| ())
    }

    fn headers(&self) -> Result<Vec<Header>, String> {
        let Some(name) = &self.auth_env else {
            return Ok(Vec::new());
        };
        match std::env::var(name) {
            Ok(token) if !token.trim().is_empty() => Ok(vec![Header {
                name: "Authorization".to_owned(),
                value: format!("Bearer {}", token.trim()),
            }]),
            _ => Err(format!("environment variable {name} is not set")),
        }
    }

    /// Whether `name` is offered from the first round.
    pub fn is_core(&self, name: &str) -> bool {
        match &self.core {
            Some(patterns) => is_allowed(patterns, name) && !patterns.is_empty(),
            None => !name.starts_with("mcp__"),
        }
    }

    /// Tool definitions to offer, filtered by `allowed` (same prefix rules
    /// as [`is_allowed`]), compacted and split into core and discoverable.
    /// `Err` means tools are unavailable this turn; the caller answers
    /// without them.
    pub fn definitions(&self, anchors: &TrustAnchors) -> Result<ToolOffer, String> {
        let endpoint = Endpoint::parse(&self.base_url, "/v1/tools")?;
        let response = get_json(
            &endpoint,
            &self.headers()?,
            Duration::from_millis(self.timeout_ms),
            anchors,
        )
        .map_err(|e| format!("{e:?}"))?;
        if !response.is_success() {
            return Err(format!("tool server HTTP {}", response.status));
        }
        let parsed: Value =
            serde_json::from_str(&response.body).map_err(|_| "tool list is not JSON")?;
        let listed = parsed["tools"]
            .as_array()
            .ok_or("tool list has no tools[]")?;
        Ok(self.offer(listed))
    }

    /// Split, filter, compact, deduplicate and sort a listed tool set.
    pub fn offer(&self, listed: &[Value]) -> ToolOffer {
        let mut seen = std::collections::BTreeSet::new();
        let mut offer = ToolOffer::default();
        for definition in listed {
            let name = definition_name(definition);
            if name.is_empty()
                || name == TOOL_CATALOG
                || name == TOOL_ENABLE
                || !is_allowed(&self.allowed, name)
                || !seen.insert(name.to_owned())
            {
                continue;
            }
            let compact = compact_definition(definition);
            if self.is_core(name) {
                offer.core.push(compact);
            } else {
                offer.discoverable.push(compact);
            }
        }
        offer
            .core
            .sort_by(|a, b| definition_name(a).cmp(definition_name(b)));
        offer
            .discoverable
            .sort_by(|a, b| definition_name(a).cmp(definition_name(b)));
        offer
    }

    /// Execute one call. Never fails: failures become an error result the
    /// model can read.
    pub fn call(
        &self,
        anchors: &TrustAnchors,
        call_id: Option<String>,
        name: &str,
        raw_arguments: &Value,
    ) -> ToolCallRecord {
        let started = Instant::now();
        let arguments = parse_arguments(raw_arguments);
        let allowed = is_allowed(&self.allowed, name);
        let outcome: Result<Value, String> = if allowed {
            (|| {
                let endpoint = Endpoint::parse(&self.base_url, "/v1/tools/call")?;
                let body = json!({"name": name, "arguments": arguments});
                let response = post_json(
                    &endpoint,
                    &body.to_string(),
                    &self.headers()?,
                    Duration::from_millis(self.timeout_ms),
                    anchors,
                )
                .map_err(|e| format!("{e:?}"))?;
                serde_json::from_str::<Value>(&response.body)
                    .map_err(|_| format!("tool server HTTP {} (non-JSON)", response.status))
            })()
        } else {
            Err(format!("tool {name} is not allowed"))
        };
        let (ok, result) = match outcome {
            Ok(reply) if reply["ok"].as_bool() == Some(true) => (true, reply["result"].clone()),
            Ok(reply) => (
                false,
                json!({"error": reply.get("error").cloned().unwrap_or(reply)}),
            ),
            Err(e) => (false, json!({"error": e})),
        };
        ToolCallRecord {
            call_id,
            name: name.to_owned(),
            arguments,
            ok,
            result: truncate(result, MAX_TOOL_RESULT_CHARS),
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// Bound what one tool result may add to the model context.
pub const MAX_TOOL_RESULT_CHARS: usize = 32_768;

fn clip_tail_preserving(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let prefix = format!(
        "[... truncated {} leading chars ...]\n",
        total.saturating_sub(max_chars)
    );
    let keep = max_chars.saturating_sub(prefix.chars().count());
    let tail: String = text.chars().skip(total.saturating_sub(keep)).collect();
    format!("{prefix}{tail}")
}

fn clip_head_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    if max_chars < 80 {
        return clip(text, max_chars);
    }
    let sep = format!(
        "\n[... truncated {} middle chars ...]\n",
        total.saturating_sub(max_chars)
    );
    let budget = max_chars.saturating_sub(sep.chars().count());
    let head_len = budget * 2 / 3;
    let tail_len = budget.saturating_sub(head_len);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(total.saturating_sub(tail_len)).collect();
    format!("{head}{sep}{tail}")
}

fn truncate(mut value: Value, max: usize) -> Value {
    let text = value.to_string();
    if text.chars().count() <= max {
        return value;
    }
    // Field-aware truncation for JSON objects: keep structured metadata
    // (`exit_code`, `eof`, `error`, `status`, `path`, ...) intact and trim
    // oversized text blobs (`stderr`/`stdout` keep tail where errors appear).
    if let Value::Object(map) = &mut value {
        let mut large_keys: Vec<(String, usize)> = map
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.chars().count())))
            .filter(|(_, len)| *len > 256)
            .collect();
        if !large_keys.is_empty() {
            large_keys.sort_by(|a, b| b.1.cmp(&a.1));
            let total_large: usize = large_keys.iter().map(|(_, n)| *n).sum();
            let overhead = text.chars().count().saturating_sub(total_large);
            let target_large = max.saturating_sub(overhead + 64);
            if target_large >= 128 {
                for (key, len) in &large_keys {
                    let share =
                        ((*len as u128) * (target_large as u128) / (total_large as u128)) as usize;
                    let cap = share.max(128);
                    if let Some(Value::String(s)) = map.get_mut(key) {
                        *s = if matches!(key.as_str(), "stderr" | "stdout" | "log" | "stderr_tail")
                        {
                            clip_tail_preserving(s, cap)
                        } else {
                            clip_head_tail(s, cap)
                        };
                    }
                }
                map.insert("truncated".to_owned(), Value::Bool(true));
                if value.to_string().chars().count() <= max {
                    return value;
                }
            }
        }
    }
    let final_text = value.to_string();
    json!({"truncated": true, "partial_json": final_text.chars().take(max).collect::<String>()})
}

/// Parse `tool_calls` out of an assistant message: (id, name, arguments).
pub fn requested_calls(message: &Value) -> Vec<(Option<String>, String, Value)> {
    message["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .filter_map(|c| {
                    let name = c["function"]["name"].as_str()?.to_owned();
                    Some((
                        c["id"].as_str().map(str::to_owned),
                        name,
                        c["function"]["arguments"].clone(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A call the model wrote out as its whole reply instead of making it —
/// `task_delegate(executor="devin", objective="…")` or `json_get({…})` —
/// as the assistant message it should have sent (call id `call_id`).
/// Only a reply that is nothing but one call to an offered tool with
/// literal arguments qualifies; anything with surrounding prose does not.
/// The call then runs through the same checks as any other.
pub fn prose_call(text: &str, offered: &[String], call_id: &str) -> Option<Value> {
    let mut body = text.trim();
    if let Some(fenced) = body.strip_prefix("```") {
        let fenced = fenced.strip_suffix("```")?;
        // Drop an info string such as ```python.
        body = fenced
            .split_once('\n')
            .map_or(fenced, |(_, code)| code)
            .trim();
    } else if let Some(ticked) = body.strip_prefix('`') {
        body = ticked.strip_suffix('`')?.trim();
    }
    let open = body.find('(')?;
    let name = body[..open].trim();
    if !offered.iter().any(|o| o == name) {
        return None;
    }
    let inner = body[open + 1..].strip_suffix(')')?.trim();
    let arguments = if inner.starts_with('{') {
        serde_json::from_str::<Value>(inner)
            .ok()
            .filter(Value::is_object)?
    } else {
        keyword_arguments(inner)?
    };
    Some(
        json!({"role": "assistant", "content": null, "tool_calls": [{
        "id": call_id, "type": "function",
        "function": {"name": name, "arguments": arguments.to_string()}}]}),
    )
}

/// `key="value", n=3, flags=["a", "b"]` as a JSON object (Python-style
/// literals: quoted strings, numbers, True/False/None, lists of them).
fn keyword_arguments(text: &str) -> Option<Value> {
    let mut rest = text.trim_start();
    let mut arguments = serde_json::Map::new();
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let key = &rest[..end];
        if key.is_empty() || key.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        rest = rest[end..].trim_start().strip_prefix('=')?.trim_start();
        let (value, after) = literal(rest)?;
        if arguments.insert(key.to_owned(), value).is_some() {
            return None;
        }
        rest = after.trim_start();
        match rest.strip_prefix(',') {
            Some(next) => rest = next.trim_start(),
            None if rest.is_empty() => {}
            None => return None,
        }
    }
    Some(Value::Object(arguments))
}

/// One literal at the start of `text`, and what follows it.
fn literal(text: &str) -> Option<(Value, &str)> {
    let first = text.chars().next()?;
    if first == '"' || first == '\'' {
        let mut out = String::new();
        let mut chars = text[1..].char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => match chars.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    other => out.push(other),
                },
                c if c == first => return Some((Value::String(out), &text[1 + i + 1..])),
                c => out.push(c),
            }
        }
        return None;
    }
    if let Some(mut rest) = text.strip_prefix('[') {
        let mut items = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                return Some((Value::Array(items), after));
            }
            let (item, after) = literal(rest)?;
            items.push(item);
            rest = after.trim_start();
            rest = rest.strip_prefix(',').unwrap_or(rest);
        }
    }
    let end = text
        .find(|c: char| matches!(c, ',' | ']' | ')') || c.is_whitespace())
        .unwrap_or(text.len());
    let value = match &text[..end] {
        "True" | "true" => Value::Bool(true),
        "False" | "false" => Value::Bool(false),
        "None" | "null" => Value::Null,
        number => serde_json::from_str::<serde_json::Number>(number)
            .ok()
            .map(Value::Number)?,
    };
    Some((value, &text[end..]))
}

/// The `tool` message that carries a record back to the model.
pub fn tool_message(record: &ToolCallRecord) -> Value {
    let content = json!({"ok": record.ok, "result": record.result}).to_string();
    let mut message = json!({"role": "tool", "name": record.name, "content": content});
    if let Some(id) = &record.call_id {
        message["tool_call_id"] = Value::String(id.clone());
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_that_is_only_a_written_call_becomes_that_call() {
        let offered = vec!["task_delegate".to_owned(), "json_get".to_owned()];
        let made = |text: &str| {
            prose_call(text, &offered, "p1").map(|m| {
                let calls = requested_calls(&m);
                assert_eq!(calls[0].0.as_deref(), Some("p1"));
                let args: Value =
                    serde_json::from_str(calls[0].2.as_str().expect("string")).expect("json");
                (calls[0].1.clone(), args)
            })
        };
        // Written by the local Gemma tier in production turns.
        assert_eq!(
            made(
                r#"task_delegate(executor="devin", kind="research", objective="忘却の導入を調べる")"#
            ),
            Some((
                "task_delegate".to_owned(),
                json!({"executor": "devin", "kind": "research", "objective": "忘却の導入を調べる"})
            ))
        );
        assert_eq!(
            made("`task_delegate(executor='Devin', objective='it\\'s \"x\"', success_criteria=['a', 'b'])`")
                .map(|(_, a)| a),
            Some(json!({"executor": "Devin", "objective": "it's \"x\"", "success_criteria": ["a", "b"]}))
        );
        assert_eq!(
            made("```python\njson_get({\"library\": \"m\", \"pointer\": \"/a\"})\n```")
                .map(|(n, _)| n),
            Some("json_get".to_owned())
        );
        assert_eq!(
            made("json_get(limit=3, strict=True, cursor=None)").map(|(_, a)| a),
            Some(json!({"limit": 3, "strict": true, "cursor": null}))
        );
        for prose in [
            "では task_delegate(objective=\"x\") を呼びます。",
            "task_status(id=\"t1\")",
            "task_delegate(objective=x)",
            "task_delegate(objective=\"x\", objective=\"y\")",
            "task_delegate(objective=\"unterminated)",
            "task_delegate（objective=\"x\"）",
            "調べてみますね。",
        ] {
            assert_eq!(made(prose), None, "{prose}");
        }
    }

    #[test]
    fn parses_openai_tool_calls() {
        let message = json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function",
             "function": {"name": "json_get", "arguments": "{\"library\":\"x\"}"}}]});
        let calls = requested_calls(&message);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.as_deref(), Some("c1"));
        assert_eq!(calls[0].1, "json_get");
    }

    #[test]
    fn disallowed_tool_is_an_error_result_not_a_request() {
        let mut config = ToolServerConfig::new("http://127.0.0.1:9");
        config.allowed = vec!["library_list".to_owned()];
        let record = config.call(&TrustAnchors::Webpki, None, "json_get", &json!("{}"));
        assert!(!record.ok);
        assert!(
            record.result["error"]
                .as_str()
                .unwrap_or("")
                .contains("not allowed")
        );
    }

    #[test]
    fn allow_list_supports_prefixes() {
        let allowed = vec!["json_get".to_owned(), "mcp__context7__*".to_owned()];
        assert!(is_allowed(&allowed, "json_get"));
        assert!(is_allowed(&allowed, "mcp__context7__query-docs"));
        assert!(!is_allowed(&allowed, "mcp__github__create_issue"));
        assert!(is_allowed(&[], "anything"));
    }

    #[test]
    fn offered_definitions_use_the_same_prefix_allowlist_as_calls() {
        use kamimusuhi_testkit::{FixtureResponse, FixtureServer};
        let body = json!({"tools": [
            {"type": "function", "function": {"name": "json_get"}},
            {"type": "function", "function": {"name": "mcp__chrome_web__google_search"}},
            {"type": "function", "function": {"name": "mcp__chrome_web__fetch_url"}},
            {"type": "function", "function": {"name": "mcp__other__write"}},
            {"type": "function", "function": {"name": ""}}
        ]})
        .to_string();
        let server = FixtureServer::always(FixtureResponse::RawHttp {
            response: format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()),
        }).expect("fixture");
        let mut config = ToolServerConfig::new(server.base_url().trim_end_matches("/v1"));
        config.allowed = vec!["json_get".into(), "mcp__chrome_web__*".into()];
        let offer = config
            .definitions(&TrustAnchors::Webpki)
            .expect("definitions");
        let names: Vec<_> = offer
            .core
            .iter()
            .chain(offer.discoverable.iter())
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "json_get",
                "mcp__chrome_web__fetch_url",
                "mcp__chrome_web__google_search"
            ]
        );
        assert_eq!(server.requests()[0].path, "/v1/tools");
    }

    #[test]
    fn large_results_are_truncated() {
        let big = json!({"x": "a".repeat(50_000)});
        let t = truncate(big, 100);
        assert_eq!(t["truncated"], true);
    }

    #[test]
    fn field_aware_truncation_preserves_metadata_and_stderr_tail() {
        let val = json!({
            "exit_code": 101,
            "end": "exited",
            "stdout": "x".repeat(20_000),
            "stderr": format!("{}error[E0425]: cannot find value `foo`", "w".repeat(20_000)),
        });
        let t = truncate(val, 2_000);
        assert_eq!(t["truncated"], true);
        assert_eq!(t["exit_code"], 101);
        assert_eq!(t["end"], "exited");
        assert!(
            t["stderr"]
                .as_str()
                .unwrap_or("")
                .contains("error[E0425]: cannot find value `foo`"),
            "stderr tail must survive truncation: {t}"
        );
        assert!(t.to_string().chars().count() <= 2_000);
    }
}

//! OpenAI-compatible chat routing across tiers.
//!
//! Select a compatible tier by lane, billing and observed health. Dispatch
//! under one request deadline and shared provider-account admission limits.

use std::collections::{BTreeMap, HashSet};
use std::sync::TryLockError;
use std::time::{Duration, Instant, SystemTime};

use kamimusuhi_resource_http::{Endpoint, Header, TrustAnchors, http};
use kamimusuhi_runtime::route_gate::{
    BillingClass, LaneRecordGrounds, RouteGate, RouteGrounds, RouteHealthGrounds, RouteLane,
    RouteProvider, RouteReason,
};
use serde_json::{Map, Value, json};

use crate::config::{TierBilling, TierCondition, TierConfig};
use crate::probes::{ROUTE_HEADER, bearer, describe};
use crate::provider_capacity::{Admission, CapacityPeek, Denied, Lease};
use crate::state::{ProbeResult, RouteEvent, RouteSkip, Shared};
use crate::util::unix_now;

/// Client-visible model name meaning "let Kamimusuhi route".
pub const AUTO_MODELS: [&str; 3] = ["kamimusuhi", "auto", "k0"];

#[derive(Debug)]
pub struct RouteRequest {
    pub body: Value,
    /// Peer asked to be served from node-local tiers only.
    pub local_only: bool,
}

#[derive(Debug)]
pub struct Routed {
    pub status: u16,
    pub body: Value,
    pub tier: Option<String>,
    pub attempts: Vec<String>,
    /// The routing event recorded for this request.
    pub event: Option<RouteEvent>,
}

impl RouteProvider for TierConfig {
    fn route_id(&self) -> &str {
        &self.name
    }

    fn billing(&self) -> BillingClass {
        match self.billing.unwrap_or(TierBilling::Metered) {
            TierBilling::Local => BillingClass::Local,
            TierBilling::Subscription => BillingClass::Subscription,
            TierBilling::FreeTier => BillingClass::FreeTier,
            TierBilling::Metered => BillingClass::Metered,
        }
    }

    fn privacy_ok_for_private_memory(&self) -> bool {
        self.privacy_ok_for_private_memory.unwrap_or(matches!(
            self.billing,
            Some(TierBilling::Local) | Some(TierBilling::Subscription)
        ))
    }

    fn context_limit_tokens(&self) -> Option<u64> {
        self.context_limit_tokens
    }

    fn approx_tpm_limit(&self) -> Option<u64> {
        self.approx_tpm_limit
    }

    fn reasoning_suppression(&self) -> bool {
        self.reasoning_suppression.unwrap_or(false)
    }

    fn route_available(&self) -> bool {
        self.billing.is_some() && !self.base_url.is_empty()
    }

    fn preferred_for(&self, lane: RouteLane) -> bool {
        self.prefer_lanes.contains(&lane)
    }
}

fn request_private(shared: &Shared, request: &RouteRequest) -> bool {
    // The node policy is a floor. An input (including a tool-generated
    // input) may request more privacy but cannot widen the eligible set.
    shared.config.routing.private_by_default
        || request
            .body
            .get("kamimusuhi_private")
            .is_some_and(|flag| flag.as_bool() != Some(false))
}

/// The lane an auto-routed request belongs to. An explicit
/// `kamimusuhi_route_lane` hint wins; otherwise the request's shape decides,
/// so callers that send plain OpenAI bodies (the Persona Core does) are not
/// all treated as fast chat.
fn requested_model(request: &RouteRequest) -> &str {
    request.body["model"].as_str().unwrap_or("kamimusuhi")
}

fn last_message(body: &Value) -> Option<&Value> {
    body.get("messages")?.as_array()?.last()
}

fn needs_tools(body: &Value) -> bool {
    let choice = &body["tool_choice"];
    choice == "required"
        || choice.is_object()
        || last_message(body).is_some_and(|message| message["role"] == "tool")
}

fn compatible_tools(tier: &TierConfig, required: bool) -> bool {
    !required
        || (tier.supports_tools != Some(false)
            && !tier
                .strip_fields
                .iter()
                .any(|field| matches!(field.as_str(), "tools" | "tool_choice")))
}

fn route_lane(shared: &Shared, request: &RouteRequest, prompt_tokens: u64) -> RouteLane {
    if request.local_only || request.body.get("model").and_then(Value::as_str) == Some("k0") {
        return RouteLane::LocalChat;
    }
    match request
        .body
        .get("kamimusuhi_route_lane")
        .and_then(Value::as_str)
    {
        Some("LOCAL_CHAT") => return RouteLane::LocalChat,
        Some("FAST_CHAT") => return RouteLane::FastChat,
        Some("DEEP_REASONING") => return RouteLane::DeepReasoning,
        Some("TOOL_TASK") => return RouteLane::ToolTask,
        Some("MEMORY_HEAVY") => return RouteLane::MemoryHeavy,
        _ => {}
    }
    // Spec §4 structured complexity: 0 is quick chat, 1 is chat or a tool
    // loop, 2..=3 demands the reasoning class.
    if let Some(complexity) = complexity(&request.body) {
        return match complexity {
            0 => RouteLane::FastChat,
            1 if needs_tools(&request.body) => RouteLane::ToolTask,
            1 => RouteLane::FastChat,
            _ => RouteLane::DeepReasoning,
        };
    }
    let last = last_message(&request.body);
    let last_role = last
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str);
    // A follow-up round of a tool loop: the person is already waiting on the
    // tools, so a first-token latency ceiling must not bench its provider.
    if needs_tools(&request.body) {
        return RouteLane::ToolTask;
    }
    if prompt_tokens >= shared.config.routing.memory_heavy_prompt_tokens {
        return RouteLane::MemoryHeavy;
    }
    // Quick everyday exchanges are short; a long request is substantive work
    // that should go to the stronger conversational tiers first.
    let input_chars = last
        .filter(|_| last_role == Some("user"))
        .and_then(|message| message.get("content"))
        .map_or(0, |content| match content {
            Value::String(text) => text.chars().count(),
            other => other.to_string().chars().count(),
        });
    if input_chars > shared.config.routing.fast_chat_max_input_chars {
        return RouteLane::DeepReasoning;
    }
    RouteLane::FastChat
}

pub(crate) fn lane_name(lane: RouteLane) -> String {
    serde_json::to_value(lane)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Estimate prompt tokens from the assembled upstream body.
pub fn prompt_tokens_est(body: &Value) -> u64 {
    // Same conservative approximation used by provider-bench.  The resident
    // sees the fully assembled OpenAI-compatible body, so this includes the
    // persona prefix/history rather than only the latest user message.
    // A direct recursive byte count mirrors serde_json's compact encoding
    // without materialising the serialized document (50-100x faster on a
    // large prompt, and zero allocation in the common path).
    json_len(body).saturating_add(2) / 3
}

/// Exact compact-JSON byte length of `value`, matching `serde_json::to_string`.
fn json_len(value: &Value) -> u64 {
    match value {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(number) => {
            // Numbers are tiny; delegate their exact ryu/itoa formatting to
            // serde_json through the allocation-free counter.
            let mut counter = ByteCounter(0);
            if serde_json::to_writer(&mut counter, number).is_ok() {
                counter.0
            } else {
                u64::try_from(number.to_string().len()).unwrap_or(u64::MAX)
            }
        }
        Value::String(text) => json_string_len(text),
        Value::Array(items) => {
            let mut total = 2u64; // [ ]
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    total = total.saturating_add(1);
                }
                total = total.saturating_add(json_len(item));
            }
            total
        }
        Value::Object(map) => {
            let mut total = 2u64; // { }
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    total = total.saturating_add(1);
                }
                total = total
                    .saturating_add(json_string_len(key))
                    .saturating_add(1) // ':'
                    .saturating_add(json_len(item));
            }
            total
        }
    }
}

/// serde_json escapes `"`, `\`, the five short control escapes, and every
/// other C0 control as `\u00xx`. Non-ASCII UTF-8 is emitted verbatim.
/// Plain ASCII is scanned eight bytes at a time with a SWAR test for quote,
/// backslash and control bytes; only a chunk containing one of those falls
/// back to per-byte accounting. This beats serde_json's own writer while
/// staying byte-exact.
fn json_string_len(text: &str) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let bytes = text.as_bytes();
    let mut extra = 0u64;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
        let quote = word ^ (0x22 * LO);
        let backslash = word ^ (0x5c * LO);
        let needs_escape = (quote.wrapping_sub(LO) & !quote & HI != 0)
            || (backslash.wrapping_sub(LO) & !backslash & HI != 0)
            || (word.wrapping_sub(0x20 * LO) & !word & HI != 0);
        if needs_escape {
            for &byte in chunk {
                extra = extra.saturating_add(escape_extra(byte));
            }
        }
    }
    for &byte in chunks.remainder() {
        extra = extra.saturating_add(escape_extra(byte));
    }
    (bytes.len() as u64).saturating_add(2).saturating_add(extra)
}

/// Additional bytes an escaped byte costs beyond the raw byte.
fn escape_extra(byte: u8) -> u64 {
    match byte {
        b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 1,
        0x00..=0x1f => 5,
        _ => 0,
    }
}

/// A `std::io::Write` sink that only counts bytes. Used for exact number
/// formatting without allocating a document.
struct ByteCounter(u64);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buffer.len() as u64);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Structured Spec §4 signals carried in an internal request body. Every one
/// of them is stripped by [`upstream_body`]; they are host-only policy.
fn complexity(body: &Value) -> Option<u8> {
    body.get("kamimusuhi_complexity")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| *value <= 3)
}

fn zdr_required(body: &Value) -> bool {
    body.get("kamimusuhi_zdr_required")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn task_kind(body: &Value) -> Option<&str> {
    body.get("kamimusuhi_task_kind")
        .and_then(Value::as_str)
        .filter(|kind| {
            matches!(
                *kind,
                "dialogue" | "research" | "coding" | "review" | "translate" | "generate" | "judge"
            )
        })
}

fn signal_id(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .map(str::to_owned)
}

fn completion_tokens_for_cost(shared: &Shared, body: &Value) -> Result<u32, String> {
    // Providers honor either spelling and both may be present after
    // extra_body merging; the priced worst case is the largest output cap
    // the sent body actually allows. Reject invalid/oversized values:
    // pricing a smaller default while forwarding null or a huge cap
    // would not bound what the provider can bill.
    let mut maximum = None;
    for key in ["max_completion_tokens", "max_tokens"] {
        if let Some(value) = body.get(key) {
            let limit = value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("cost guard: invalid {key}"))?;
            maximum = Some(maximum.map_or(limit, |previous: u32| previous.max(limit)));
        }
    }
    Ok(maximum.unwrap_or(shared.config.routing.max_completion_tokens_for_cost))
}

fn prompt_chars(body: &Value) -> usize {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .map(|m| match m.get("content") {
                    Some(Value::String(s)) => s.chars().count(),
                    Some(other) => other.to_string().len(),
                    None => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Tiers to try, in order, with the backend model for each.
pub fn plan<'a>(
    shared: &'a Shared,
    request: &RouteRequest,
) -> Result<Vec<(&'a TierConfig, String)>, String> {
    let tokens = prompt_tokens_est(&request.body);
    let lane = AUTO_MODELS
        .contains(&requested_model(request))
        .then(|| route_lane(shared, request, tokens));
    let selection = select(shared, request, lane, tokens, true)?;
    if selection.choices.is_empty() {
        return Err("no eligible tier".to_owned());
    }
    Ok(selection
        .choices
        .into_iter()
        .map(|c| (c.tier, c.model))
        .collect())
}

struct Choice<'a> {
    tier: &'a TierConfig,
    model: String,
    reason: &'static str,
    /// Capacity snapshot taken when this candidate was ranked.
    capacity: CapacityPeek,
    p50: u64,
    p90: u64,
    /// Route-gate grounds captured when the candidate was placed.
    grounds: RouteGrounds,
}

#[derive(Default)]
struct Selection<'a> {
    choices: Vec<Choice<'a>>,
    skipped: Vec<RouteSkip>,
}

fn select<'a>(
    shared: &'a Shared,
    request: &RouteRequest,
    lane: Option<RouteLane>,
    prompt_tokens: u64,
    use_quality: bool,
) -> Result<Selection<'a>, String> {
    let tiers = &shared.config.tiers;
    let requested = requested_model(request);
    let private = request_private(shared, request);
    let tool_required = needs_tools(&request.body);

    // Forced tier: `hai` or `hai/glm-5.3`. Explicit routing still obeys
    // the privacy wall and local-only boundary; cost limits are enforced at
    // call time below.
    let Some(lane) = lane else {
        let (name, model) = requested.split_once('/').unwrap_or((requested, ""));
        let tier = tiers
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| format!("unknown model or tier {requested:?}"))?;
        if request.local_only && !tier.node_local {
            return Err(format!("tier {name} is not local to this node"));
        }
        if tier.billing.is_none() {
            return Err(format!("tier {name} has no declared billing class"));
        }
        if private && !tier.privacy_ok_for_private_memory() {
            return Err(format!("tier {name} is not eligible for private memory"));
        }
        if zdr_required(&request.body) && !zdr_ok(tier) {
            return Err(format!(
                "tier {name} is not eligible for the requested retention policy"
            ));
        }
        if !compatible_tools(tier, tool_required) {
            return Err(format!("tier {name} does not support required tools"));
        }
        let capacity = shared.provider_capacity.peek(
            tier.capacity_group(),
            shared
                .config
                .routing
                .provider_capacity
                .get(tier.capacity_group()),
        );
        if let Some(reason) = capacity_block_reason(capacity) {
            return Ok(Selection {
                skipped: vec![RouteSkip {
                    tier: tier.name.clone(),
                    reason,
                }],
                ..Selection::default()
            });
        }
        let model = if model.is_empty() {
            tier.model.clone()
        } else {
            model.to_owned()
        };
        return Ok(Selection {
            choices: vec![Choice {
                tier,
                model,
                reason: "explicit",
                capacity,
                p50: 0,
                p90: 0,
                grounds: RouteGrounds {
                    reason: RouteReason::Primary,
                    lane: None,
                    billing: tier.billing(),
                    billing_rank: 0,
                    preferred: false,
                    privacy_checked: private,
                    prompt_tokens,
                    context_limit: tier.context_limit_tokens(),
                    tpm_limit: tier.approx_tpm_limit(),
                    est_ttft_ms: None,
                    measured: false,
                    health: RouteHealthGrounds {
                        cooling_down: false,
                        consecutive_failures: 0,
                        window_requests: 0,
                        window_failures: 0,
                        failure_rate_bps: None,
                    },
                    lane_record: LaneRecordGrounds {
                        lane: None,
                        samples: 0,
                        success_rate_bps: None,
                        quality_samples: 0,
                        quality_bps: None,
                    },
                },
            }],
            ..Selection::default()
        });
    };

    let small = requested == "k0"
        || prompt_chars(&request.body) <= shared.config.routing.small_request_chars;
    let gate = RouteGate {
        fast_chat_ttft_ceiling_ms: Some(shared.config.routing.fast_chat_latency_ceiling_ms),
        // Models probes observe availability, not whether generation works.
        // Bench from the first live completion failure, even after many
        // earlier successes; the shared gate's bounded retry still applies.
        failure_window_min: 1,
        failure_rate_threshold: 0.0,
        ..Default::default()
    };
    let health = shared
        .route_health
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let candidates = gate.select(lane, tiers, prompt_tokens, private, &health, Instant::now());
    drop(health);

    let eligible: HashSet<&str> = candidates.iter().map(|c| c.spec.name.as_str()).collect();
    let zdr = zdr_required(&request.body);
    let state = shared.tiers.read().unwrap_or_else(|p| p.into_inner());
    let mut selection = Selection::default();
    let mut excluded = HashSet::new();
    let mut peeks = BTreeMap::new();
    for tier in tiers {
        let reason = if (request.local_only && !tier.node_local)
            || (lane == RouteLane::LocalChat && tier.billing() != BillingClass::Local)
        {
            "local_only"
        } else if private && !tier.privacy_ok_for_private_memory() {
            "privacy"
        } else if zdr && !zdr_ok(tier) {
            "zdr_required"
        } else if tier.condition == TierCondition::SmallRequest && !small {
            "request_too_large"
        } else if !compatible_tools(tier, tool_required) {
            "tools_unsupported"
        } else if state
            .get(&tier.name)
            .is_some_and(|probe| probe.detail["configured_model_listed"] == false)
        {
            "configured_model_missing"
        } else if !tier.route_available() {
            "unavailable"
        } else if tier
            .context_limit_tokens
            .is_some_and(|limit| prompt_tokens > limit)
            || tier
                .approx_tpm_limit
                .is_some_and(|limit| prompt_tokens > limit)
        {
            "context_limit"
        } else if !eligible.contains(tier.name.as_str()) {
            "health_cooldown"
        } else {
            // Capacity disqualifiers are checked before dispatch: a tier in
            // 429 cooldown or with an exhausted rolling window cannot serve
            // this turn, so trying it only wastes the budget.
            let capacity = shared.provider_capacity.peek(
                tier.capacity_group(),
                shared
                    .config
                    .routing
                    .provider_capacity
                    .get(tier.capacity_group()),
            );
            if let Some(reason) = capacity_block_reason(capacity) {
                excluded.insert(tier.name.as_str());
                selection.skipped.push(RouteSkip {
                    tier: tier.name.clone(),
                    reason,
                });
            } else {
                peeks.insert(tier.name.as_str(), capacity);
            }
            continue;
        };
        excluded.insert(tier.name.as_str());
        selection.skipped.push(RouteSkip {
            tier: tier.name.clone(),
            reason,
        });
    }

    let mut down = Vec::new();
    let mut unprobed = Vec::new();
    for candidate in candidates {
        let tier = candidate.spec;
        if excluded.contains(tier.name.as_str()) {
            continue;
        }
        let p50 = state.get(&tier.name).map_or(0, ProbeResult::latency_p50_ms);
        let p90 = state.get(&tier.name).map_or(0, ProbeResult::latency_p90_ms);
        let capacity = peeks.get(tier.name.as_str()).copied().unwrap_or_default();
        let mut choice = Choice {
            tier,
            model: tier.model.clone(),
            reason: candidate.reason.as_str(),
            capacity,
            p50,
            p90,
            grounds: candidate.grounds,
        };
        match state.get(&tier.name) {
            Some(probe) if probe.healthy => selection.choices.push(choice),
            Some(probe) if probe.checked_at != 0 => {
                choice.reason = "last_resort";
                down.push(choice);
            }
            _ => {
                choice.reason = "unprobed";
                unprobed.push(choice);
            }
        }
    }
    selection.choices.extend(unprobed);
    if selection.choices.is_empty() {
        selection.choices = down;
    } else {
        selection
            .skipped
            .extend(down.into_iter().map(|choice| RouteSkip {
                tier: choice.tier.name.clone(),
                reason: "probe_failed",
            }));
    }
    // Within the same lane/billing priority, idle peers lead and busy tiers
    // remain as a queued fallback. Rank evaluated generation quality only
    // within this band, then use latency, headroom and quota expiry.
    let baseline = selection
        .choices
        .iter()
        .min_by_key(|choice| capacity_order(lane, choice, false))
        .map(|choice| choice.tier.name.as_str());
    selection
        .choices
        .sort_by_cached_key(|choice| capacity_order(lane, choice, use_quality));
    if let Some(winner) = selection.choices.first_mut()
        && Some(winner.tier.name.as_str()) != baseline
    {
        winner.reason = "generation_quality";
        winner.grounds.reason = RouteReason::Primary;
    }
    Ok(selection)
}

fn capacity_block_reason(capacity: CapacityPeek) -> Option<&'static str> {
    if capacity.cooling_down {
        Some("capacity_cooldown")
    } else if capacity.window_exhausted {
        Some("capacity_window_exhausted")
    } else {
        None
    }
}

/// `kamimusuhi_zdr_required` hard-pins the zero-data-retention class: an
/// explicit declaration, HAI, or a tier already trusted with private memory.
fn zdr_ok(tier: &TierConfig) -> bool {
    tier.zdr_ok || tier.name.starts_with("hai") || tier.privacy_ok_for_private_memory()
}

fn capacity_class_rank(lane: RouteLane, billing: BillingClass) -> usize {
    match lane {
        RouteLane::FastChat => match billing {
            BillingClass::FreeTier => 0,
            BillingClass::Subscription | BillingClass::Local => 1,
            BillingClass::Metered => 2,
        },
        RouteLane::LocalChat => usize::from(billing != BillingClass::Local),
        RouteLane::DeepReasoning | RouteLane::ToolTask | RouteLane::MemoryHeavy => match billing {
            BillingClass::Subscription | BillingClass::Local => 0,
            BillingClass::Metered => 1,
            BillingClass::FreeTier => 2,
        },
        _ => 3,
    }
}

// An unknown tier keeps its opportunity to earn a grade. A single bad
// response cannot exile it. Deciles avoid reacting to tiny differences.
fn quality_penalty(record: LaneRecordGrounds) -> u16 {
    if record.quality_samples < 4 {
        return 0;
    }
    10_000u16.saturating_sub(record.quality_bps.unwrap_or(10_000)) / 1_000
}

type CapacityOrder = (usize, usize, usize, u16, u64, u64, u32, u32);

fn capacity_order(lane: RouteLane, choice: &Choice<'_>, use_quality: bool) -> CapacityOrder {
    let headroom = (choice.capacity.min_headroom_ratio * 1000.0) as u32;
    let urgency = (choice.capacity.prepaid_urgency * 1000.0) as u32;
    (
        usize::from(!choice.tier.preferred_for(lane)),
        capacity_class_rank(lane, choice.tier.billing()),
        usize::from(choice.capacity.is_busy()),
        if use_quality {
            quality_penalty(choice.grounds.lane_record)
        } else {
            0
        },
        choice.p50,
        choice.p90,
        // Lower rank = more headroom / more urgent quota to spend.
        1000u32.saturating_sub(headroom),
        1000u32.saturating_sub(urgency),
    )
}
/// The body actually sent to `tier`: routing-owned fields set, host-only
/// hints removed, and the tier's own field adjustments applied.
fn upstream_body(
    tier: &TierConfig,
    model: &str,
    body: &Value,
    default_max_tokens: Option<u32>,
) -> Value {
    let mut upstream = body.clone();
    if let Value::Object(map) = &mut upstream {
        map.insert("model".into(), Value::String(model.to_owned()));
        // Streaming is re-synthesized by the server from the full reply.
        map.insert("stream".into(), Value::Bool(false));
        map.remove("stream_options");
        // Host-only policy hints must never be forwarded to providers.
        map.remove("kamimusuhi_private");
        map.remove("kamimusuhi_route_lane");
        map.remove("kamimusuhi_identity_pins");
        map.remove("kamimusuhi_complexity");
        map.remove("kamimusuhi_zdr_required");
        map.remove("kamimusuhi_task_kind");
        map.remove("kamimusuhi_task_id");
        map.remove("kamimusuhi_parent_id");
        for field in &tier.strip_fields {
            if !matches!(field.as_str(), "model" | "stream" | "messages") {
                map.remove(field);
            }
        }
        if let Some(extra) = &tier.extra_body {
            for (key, value) in extra {
                if !matches!(key.as_str(), "model" | "stream" | "messages") {
                    map.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        }
        if let Some(max_tokens) = default_max_tokens
            && !map.contains_key("max_tokens")
            && !map.contains_key("max_completion_tokens")
        {
            // OpenAI-compatible providers universally used by this router
            // accept max_tokens; bounding output makes the cost pre-flight
            // estimate an enforceable upper bound for metered fallbacks.
            map.insert("max_tokens".into(), Value::from(max_tokens));
        }
        if let Some(floor) = tier.min_completion_tokens {
            let floor_u64 = u64::from(floor);
            if let Some(existing) = map.get("max_completion_tokens").and_then(Value::as_u64) {
                if existing < floor_u64 {
                    map.insert("max_completion_tokens".into(), Value::from(floor));
                }
            } else if let Some(existing) = map.get("max_tokens").and_then(Value::as_u64) {
                if existing < floor_u64 {
                    map.insert("max_tokens".into(), Value::from(floor));
                }
            } else {
                map.insert("max_tokens".into(), Value::from(floor));
            }
        }
    }
    upstream
}

/// Send an already-shaped upstream body to `tier` and validate the reply.
/// Callers build the body once with [`upstream_body`] so the same JSON
/// that a guard priced is the JSON on the wire.
fn call_tier(
    tier: &TierConfig,
    mut upstream: Value,
    identity_pin: Option<&str>,
    identity_pins: Option<&Value>,
    session_id: &str,
    lease: &Lease<'_>,
    deadline: Deadline,
) -> Result<WireReply, DispatchError> {
    let mut headers: Vec<Header> =
        bearer(tier.auth_env.as_deref()).map_err(DispatchError::Policy)?;
    if let Some(header_name) = tier
        .session_header
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        headers.push(Header {
            name: header_name.to_owned(),
            value: session_id.to_owned(),
        });
        headers.push(Header {
            name: "User-Agent".to_owned(),
            value: format!("kamimusuhi-resident/{}", env!("CARGO_PKG_VERSION")),
        });
    }
    if tier.peer_local_only {
        headers.push(Header {
            name: ROUTE_HEADER.to_owned(),
            value: "local".to_owned(),
        });
    }
    if let Some(pin) = identity_pin {
        headers.push(Header {
            name: crate::identity::HEADER.to_owned(),
            value: pin.to_owned(),
        });
    }
    if identity_pin.is_some()
        && let Some(pins) = identity_pins
    {
        upstream
            .as_object_mut()
            .ok_or_else(|| DispatchError::Policy("invalid upstream request".into()))?
            .insert("kamimusuhi_identity_pins".to_owned(), pins.clone());
    }
    let endpoint =
        Endpoint::parse(&tier.base_url, "/chat/completions").map_err(DispatchError::Policy)?;
    let serialized = upstream.to_string();
    deadline.timeout()?;
    let capacity = lease.admit().map_err(DispatchError::Capacity)?;
    let timeout = deadline.timeout()?;
    let started = Instant::now();
    let response = http::request(
        "POST",
        &endpoint,
        &serialized,
        &headers,
        timeout,
        &TrustAnchors::Webpki,
    )
    .map_err(|error| DispatchError::upstream(describe(&error)))?;
    if !(200..300).contains(&response.status) {
        if response.status == 429 {
            lease.cool_down(retry_after(&response.headers, SystemTime::now()));
        }
        return Err(DispatchError::Upstream {
            message: format!("HTTP {}", response.status),
            affects_health: !matches!(response.status, 400 | 413 | 422 | 429),
        });
    }
    let value: Value = serde_json::from_str(&response.body)
        .map_err(|_| DispatchError::upstream("reply is not JSON".into()))?;
    let has_choice = value
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|c| !c.is_empty());
    if !has_choice {
        return Err(DispatchError::upstream("reply has no choices".into()));
    }
    if response_kind(&value).is_none() {
        // Reasoning is not a final expression or an executable tool call.
        // Do not accept a reasoning-only 200 and prevent a usable fallback.
        // Only a closed metadata vocabulary can enter diagnostic records.
        return Err(DispatchError::upstream(format!(
            "reply has no usable content, tool calls or refusal (finish_reason={})",
            completion_finish_reason(&value)
        )));
    }
    if !satisfies_tool_choice(&value, &upstream["tool_choice"]) {
        return Err(DispatchError::Upstream {
            message: "reply omitted the required tool call".into(),
            affects_health: false,
        });
    }
    Ok(WireReply {
        body: value,
        latency: started.elapsed(),
        capacity,
    })
}

fn retry_after(headers: &[(String, String)], now: SystemTime) -> Duration {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .filter_map(|(_, value)| {
            let value = value.trim();
            value
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    let time = httpdate::parse_http_date(value).ok()?;
                    Some(time.duration_since(now).unwrap_or(Duration::ZERO))
                })
        })
        .max()
        .unwrap_or(Duration::from_secs(60))
        .clamp(Duration::from_secs(1), Duration::from_secs(31 * 86400))
}

fn nonblank_string(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

/// The first choice is the one consumed by Persona and the SSE adapter.
/// Preserve refusals and standard function calls without promoting reasoning.
fn response_kind(value: &Value) -> Option<&'static str> {
    let message = value.pointer("/choices/0/message")?;
    if nonblank_string(&message["refusal"]) {
        return Some("refusal");
    }
    if nonblank_string(&message["content"]) {
        return Some("content");
    }
    valid_calls(message).map(|_| "tool_calls")
}

fn valid_calls(message: &Value) -> Option<&[Value]> {
    let calls = message["tool_calls"].as_array()?;
    (!calls.is_empty()
        && calls.iter().all(|call| {
            call["type"] == "function"
                && nonblank_string(&call["id"])
                && nonblank_string(&call["function"]["name"])
                && call["function"]["arguments"].is_string()
        }))
    .then_some(calls.as_slice())
}

fn satisfies_tool_choice(reply: &Value, choice: &Value) -> bool {
    if choice != "required" && !choice.is_object() {
        return true;
    }
    let message = &reply["choices"][0]["message"];
    nonblank_string(&message["refusal"])
        || valid_calls(message).is_some_and(|calls| {
            choice
                .pointer("/function/name")
                .and_then(Value::as_str)
                .is_none_or(|name| calls.iter().all(|call| call["function"]["name"] == name))
        })
}

/// Upstream metadata is untrusted too; never copy arbitrary provider text
/// into failure diagnostics or the metadata-only completion fields.
fn completion_finish_reason(value: &Value) -> &'static str {
    match value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
    {
        Some("stop") => "stop",
        Some("length") => "length",
        Some("tool_calls") => "tool_calls",
        Some("function_call") => "function_call",
        Some("content_filter") => "content_filter",
        Some(_) => "unknown",
        None => "missing",
    }
}

struct WireReply {
    body: Value,
    latency: Duration,
    capacity: Admission,
}

struct GuardedReply {
    wire: WireReply,
    usage: TurnUsage,
    cost_usd: Option<f64>,
    cost_kind: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct Deadline {
    started: Instant,
    budget: Duration,
}

impl Deadline {
    fn remaining(self) -> Duration {
        self.budget.saturating_sub(self.started.elapsed())
    }

    fn timeout(self) -> Result<Duration, DispatchError> {
        let left = self.remaining();
        if left < Duration::from_millis(1) {
            return Err(DispatchError::Deadline);
        }
        Ok(left)
    }
}

enum DispatchError {
    Capacity(Denied),
    Deadline,
    MeteredBusy,
    Policy(String),
    Upstream {
        message: String,
        affects_health: bool,
    },
}

impl DispatchError {
    fn upstream(message: String) -> Self {
        Self::Upstream {
            message,
            affects_health: true,
        }
    }

    fn skip_reason(&self) -> Option<&'static str> {
        Some(match self {
            Self::Capacity(denied) => denied.code(),
            Self::Deadline => "deadline_exhausted",
            Self::MeteredBusy => "metered_busy",
            Self::Policy(message) if message.starts_with("cost guard:") => "cost_guard",
            Self::Policy(_) => "local_policy",
            Self::Upstream { .. } => return None,
        })
    }
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Policy(message) | Self::Upstream { message, .. } => message,
            _ => self.skip_reason().unwrap_or_default(),
        })
    }
}

#[cfg(test)]
fn call_tier_guarded(
    shared: &Shared,
    tier: &TierConfig,
    model: &str,
    body: &Value,
) -> Result<GuardedReply, String> {
    let deadline = Deadline {
        started: Instant::now(),
        budget: Duration::from_secs(tier.timeout_secs),
    };
    dispatch_tier(shared, tier, model, body, deadline, None).map_err(|error| error.to_string())
}

fn dispatch_tier(
    shared: &Shared,
    tier: &TierConfig,
    model: &str,
    body: &Value,
    deadline: Deadline,
    wait_until: Option<Instant>,
) -> Result<GuardedReply, DispatchError> {
    deadline.timeout()?;
    let group = tier.capacity_group();
    let lease = shared
        .provider_capacity
        .acquire(
            group,
            shared.config.routing.provider_capacity.get(group),
            wait_until,
        )
        .map_err(DispatchError::Capacity)?;
    let identity_pins = body.get("kamimusuhi_identity_pins");
    let identity_pin =
        request_identity_pin(shared, tier, identity_pins).map_err(DispatchError::Policy)?;
    let metered = tier.billing == Some(TierBilling::Metered);
    let session_key = body
        .get("kamimusuhi_parent_id")
        .or_else(|| body.get("kamimusuhi_task_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&shared.config.node.id);
    let sanitized_key: String = session_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let session_id = format!("ses_kamimusuhi_{sanitized_key}");
    let upstream = upstream_body(
        tier,
        model,
        body,
        metered.then_some(shared.config.routing.max_completion_tokens_for_cost),
    );
    if !metered {
        let wire = call_tier(
            tier,
            upstream,
            identity_pin.as_deref(),
            identity_pins,
            &session_id,
            &lease,
            deadline,
        )?;
        let usage = usage_of(&wire.body);
        let (cost_usd, cost_kind) = cost_of(tier, &usage);
        return Ok(GuardedReply {
            wire,
            usage,
            cost_usd,
            cost_kind,
        });
    }

    let price = tier
        .input_usd_per_mtok
        .zip(tier.output_usd_per_mtok)
        .ok_or_else(|| {
            DispatchError::Policy("cost guard: metered tier has no declared price".into())
        })?;
    let prompt_tokens = prompt_tokens_est(&upstream);
    let max_completion_tokens =
        completion_tokens_for_cost(shared, &upstream).map_err(DispatchError::Policy)?;
    // Paid calls still share the production spend lock. Do not wait with a
    // provider slot held when a different paid call is already in progress.
    let mut guard = match shared.cost_guard.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return Err(DispatchError::MeteredBusy),
    };
    let estimate = guard.estimate(Some(price), prompt_tokens, max_completion_tokens);
    guard
        .permit(estimate)
        .map_err(|error| DispatchError::Policy(format!("cost guard: {error}")))?;
    let result = call_tier(
        tier,
        upstream,
        identity_pin.as_deref(),
        identity_pins,
        &session_id,
        &lease,
        deadline,
    );
    let (cost, reply) = match result {
        Ok(wire) => {
            let usage = usage_of(&wire.body);
            let (reported_cost, reported_kind) = cost_of(tier, &usage);
            let cost_usd = reported_cost.or(estimate);
            let cost_kind = reported_kind.or_else(|| estimate.map(|_| "estimate"));
            (
                cost_usd,
                Ok(GuardedReply {
                    wire,
                    usage,
                    cost_usd,
                    cost_kind,
                }),
            )
        }
        // A failed upstream attempt may still have been billed.
        Err(error @ DispatchError::Upstream { .. }) => (estimate, Err(error)),
        Err(error) => return Err(error),
    };
    if let Some(cost) = cost {
        guard.record_cost(cost);
    } else {
        guard.record_unpriced();
    }
    reply
}

fn request_identity_pin(
    shared: &Shared,
    tier: &TierConfig,
    identity_pins: Option<&Value>,
) -> Result<Option<String>, String> {
    if let Some(pins) = identity_pins {
        crate::identity::supplied_pins(pins)?;
    }
    let identity_pin = if let Some(pins) = identity_pins {
        if crate::identity::is_peer(shared, &tier.base_url)? {
            Some(
                pins[crate::identity::canonical_endpoint(&tier.base_url)?]
                    .as_str()
                    .ok_or("IDENTITY_PEER_UNVERIFIED")?
                    .to_owned(),
            )
        } else {
            None
        }
    } else {
        crate::identity::peer_pin(shared, &tier.base_url)?
    };
    if tier.peer_local_only && identity_pin.is_none() {
        return Err("IDENTITY_PEER_UNVERIFIED".to_owned());
    }
    Ok(identity_pin)
}

pub fn route(shared: &Shared, request: &RouteRequest) -> Routed {
    route_request(shared, request, true, true)
}

pub(crate) fn route_decision(shared: &Shared, request: &RouteRequest) -> Routed {
    // Judging an answer is a different task than generating it. Never rank
    // a judge using its score as an author.
    route_request(shared, request, true, false)
}

/// The judge shares dispatch and capacity, but its review payload and last
/// route must not appear as a user conversation.
pub(crate) fn route_for_judge(shared: &Shared, request: &RouteRequest) -> Routed {
    route_request(shared, request, false, false)
}

fn route_request(
    shared: &Shared,
    request: &RouteRequest,
    user_turn: bool,
    use_quality: bool,
) -> Routed {
    let started = Instant::now();
    let tokens = prompt_tokens_est(&request.body);
    let zdr = zdr_required(&request.body);
    let lane = AUTO_MODELS
        .contains(&requested_model(request))
        .then(|| route_lane(shared, request, tokens));
    let mut event = RouteEvent {
        lane: lane.map(lane_name),
        ..RouteEvent::default()
    };
    let Selection {
        choices,
        mut skipped,
    } = match select(shared, request, lane, tokens, use_quality) {
        Ok(selection) => selection,
        Err(error) => {
            record_route(shared, &mut event, started, true, user_turn);
            emit_routing_ledger(shared, request, &event, None, 0);
            return Routed {
                status: 400,
                body: error_body(&error, "invalid_request_error"),
                tier: None,
                attempts: Vec::new(),
                event: Some(event),
            };
        }
    };
    let timeout = shared
        .config
        .routing
        .request_timeout_secs
        .unwrap_or_else(|| {
            choices
                .iter()
                .map(|choice| choice.tier.timeout_secs)
                .max()
                .unwrap_or(0)
        });
    let deadline = Deadline {
        started,
        budget: Duration::from_secs(timeout),
    };
    let mut queue_retry = None;
    let mut remaining_choices = choices.len();
    let mut next = choices.iter();
    let mut fallback_reason = None;
    let mut response = None;
    let mut failures = Vec::new();
    let mut selected_capacity = None;
    let mut escalations = 0u32;
    loop {
        let (choice, attempt_count, queue) = if let Some(choice) = next.next() {
            let attempt_count = remaining_choices;
            remaining_choices -= 1;
            (choice, attempt_count, false)
        } else if let Some(choice) = queue_retry.take() {
            (choice, 1, true)
        } else {
            break;
        };
        let tier = choice.tier;
        // Even a failed first attempt leaves the grounds that placed it.
        event.grounds = Some(choice.grounds.clone());
        let time_left = deadline.remaining();
        // Reserve time for the remaining alternatives, and carry unused time
        // forward when an attempt fails quickly or has a smaller tier cap.
        let attempt_budget = (time_left / u32::try_from(attempt_count).unwrap_or(u32::MAX))
            .min(Duration::from_secs(tier.timeout_secs));
        let attempt = Deadline {
            started: Instant::now(),
            budget: attempt_budget,
        };
        let queue_until = queue.then(|| {
            let wait = capacity_wait(shared, zdr).min(attempt_budget / 2);
            attempt.started + wait
        });
        match dispatch_tier(
            shared,
            tier,
            &choice.model,
            &request.body,
            attempt,
            queue_until,
        ) {
            Ok(reply) => {
                let WireReply {
                    mut body,
                    latency,
                    capacity,
                } = reply.wire;
                let actual_model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|model| !model.trim().is_empty())
                    .unwrap_or(&choice.model)
                    .to_owned();
                let at = unix_now();
                let ms = latency_ms(latency);
                let usage = reply.usage;
                shared.usage.record_attempt(&RouteEvent {
                    at,
                    tier: Some(tier.name.clone()),
                    model: Some(actual_model.clone()),
                    billing: tier.billing.map(|b| b.as_str().to_owned()),
                    latency_ms: ms,
                    ok: true,
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    cached_tokens: usage.cached_tokens,
                    cache_write_tokens: usage.cache_write_tokens,
                    cost_usd: reply.cost_usd,
                    cost_kind: reply.cost_kind.map(str::to_owned),
                    ..RouteEvent::default()
                });
                if choice.model == tier.model {
                    observe_success(shared, tier, lane, usage, ms);
                    shared.record_tier_completion(&tier.name, ms);
                }
                // Charge real post-completion tokens/spend so rolling token
                // and USD windows stay accurate; this also clears 429
                // backoff escalation for the account group.
                let charged_tokens = usage
                    .prompt_tokens
                    .unwrap_or(0)
                    .saturating_add(usage.completion_tokens.unwrap_or(0));
                shared.provider_capacity.record_usage(
                    tier.capacity_group(),
                    shared
                        .config
                        .routing
                        .provider_capacity
                        .get(tier.capacity_group()),
                    charged_tokens,
                    reply.cost_usd.unwrap_or(0.0),
                );
                selected_capacity = Some(choice.capacity);
                event.selection_reason = Some(if queue {
                    "capacity_queue"
                } else {
                    fallback_reason.unwrap_or(choice.reason)
                });
                event.capacity = Some(capacity);
                event.tier = Some(tier.name.clone());
                event.model = Some(actual_model.clone());
                event.billing = tier.billing.map(|b| b.as_str().to_owned());
                event.prompt_tokens = usage.prompt_tokens;
                event.completion_tokens = usage.completion_tokens;
                event.cached_tokens = usage.cached_tokens;
                event.cache_write_tokens = usage.cache_write_tokens;
                event.cost_usd = reply.cost_usd;
                event.cost_kind = reply.cost_kind.map(str::to_owned);
                event.ok = true;
                if let Value::Object(map) = &mut body {
                    map.insert(
                        "kamimusuhi_route".into(),
                        json!({
                            "tier": tier.name,
                            "model": actual_model,
                            "billing": tier.billing.map(|b| b.as_str()),
                            "cost_usd": reply.cost_usd,
                            "cost_kind": reply.cost_kind,
                            "prompt_tokens": usage.prompt_tokens,
                            "completion_tokens": usage.completion_tokens,
                            "cached_tokens": usage.cached_tokens,
                            "cache_write_tokens": usage.cache_write_tokens,
                            "attempts": event.attempts,
                        }),
                    );
                }
                event.attempts.push(format!("{}:ok", tier.name));
                response = Some(body);
                break;
            }
            Err(error) => {
                escalations = escalations.saturating_add(1);
                failures.push(format!("{}:{error}", tier.name));
                if let Some(reason) = error.skip_reason() {
                    skipped.push(RouteSkip {
                        tier: tier.name.clone(),
                        reason,
                    });
                }
                match error {
                    DispatchError::Capacity(denied) => {
                        fallback_reason = Some("capacity_fallback");
                        if denied == Denied::Busy
                            && !queue
                            && capacity_wait(shared, zdr) != Duration::ZERO
                        {
                            queue_retry.get_or_insert(choice);
                        }
                    }
                    DispatchError::Upstream {
                        message,
                        affects_health,
                    } => {
                        let ms = latency_ms(attempt.started.elapsed());
                        shared.usage.record_attempt(&RouteEvent {
                            at: unix_now(),
                            tier: Some(tier.name.clone()),
                            model: Some(choice.model.clone()),
                            billing: tier.billing.map(|b| b.as_str().to_owned()),
                            latency_ms: ms,
                            ..RouteEvent::default()
                        });
                        if affects_health && choice.model == tier.model {
                            observe_failure(shared, tier, &message, ms, lane);
                        }
                        event.attempts.push(format!("{}:{message}", tier.name));
                        fallback_reason = Some("provider_fallback");
                    }
                    DispatchError::Policy(message) => {
                        event.attempts.push(format!("{}:{message}", tier.name));
                    }
                    DispatchError::MeteredBusy | DispatchError::Deadline => {}
                }
            }
        }
    }
    event.skipped = skipped;
    record_route(shared, &mut event, started, false, user_turn);
    emit_routing_ledger(shared, request, &event, selected_capacity, escalations);
    let (status, body) = match response {
        Some(body) => {
            if user_turn && shared.config.routing.log_conversations && !request.local_only {
                let _ = shared.spool.append_sync(
                    "conversations",
                    json!({
                        "tier": event.tier,
                        "latency_ms": event.latency_ms,
                        "request": {"model": request.body.get("model"), "messages": request.body.get("messages")},
                        "response": body.pointer("/choices/0/message"),
                        "response_kind": response_kind(&body),
                        "finish_reason": completion_finish_reason(&body),
                        "usage": body.get("usage"),
                    }),
                );
            }
            (200, body)
        }
        None => {
            let message = if failures.is_empty() {
                "no eligible tier".to_owned()
            } else {
                format!("all tiers failed: {}", failures.join("; "))
            };
            (503, error_body(&message, "service_unavailable"))
        }
    };
    Routed {
        status,
        body,
        tier: event.tier.clone(),
        attempts: event.attempts.clone(),
        event: Some(event),
    }
}

fn latency_ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// Bounded FIFO wait for a busy capacity group. ZDR-required turns prefer
/// waiting on their pinned (HAI) capacity over spilling to a non-ZDR tier,
/// so they keep a small floor even when the operator set zero wait.
fn capacity_wait(shared: &Shared, zdr_required: bool) -> Duration {
    let configured = shared.config.routing.capacity_wait_ms;
    let milliseconds = if zdr_required && configured == 0 {
        500
    } else {
        configured
    };
    Duration::from_millis(milliseconds)
}

/// Spec §7 Routing Ledger: no prompt text, only signals, the decision, a
/// capacity snapshot and the measured outcome. Written on every routed turn
/// (invalid requests included) so evaluations can reconstruct why a model was
/// chosen and which candidates were skipped.
fn emit_routing_ledger(
    shared: &Shared,
    request: &RouteRequest,
    event: &RouteEvent,
    capacity: Option<CapacityPeek>,
    escalation_count: u32,
) {
    let skipped: Vec<Value> = event
        .skipped
        .iter()
        .map(|skip| json!({"tier": skip.tier, "reason": skip.reason}))
        .collect();
    let record = json!({
        "at": event.at,
        "task_id": signal_id(&request.body, "kamimusuhi_task_id"),
        "parent_id": signal_id(&request.body, "kamimusuhi_parent_id"),
        "signals": {
            "lane": event.lane,
            "complexity": complexity(&request.body),
            "private": request_private(shared, request),
            "zdr_required": zdr_required(&request.body),
            "tool_required": needs_tools(&request.body),
            "task_kind": task_kind(&request.body),
        },
        "decision": {
            "tier": event.tier,
            "model": event.model,
            "reason": event.selection_reason,
            "grounds": event.grounds,
            "skipped": skipped,
        },
        "capacity_snapshot": {
            "peek": capacity,
            "admission": event.capacity,
        },
        "outcome": {
            "ok": event.ok,
            "latency_ms": event.latency_ms,
            "cost_usd": event.cost_usd,
            "prompt_tokens": event.prompt_tokens,
            "completion_tokens": event.completion_tokens,
        },
        "escalation_count": escalation_count,
    });
    let _ = shared.spool.append("logs/routing_ledger", record);
}

fn record_route(
    shared: &Shared,
    event: &mut RouteEvent,
    started: Instant,
    invalid: bool,
    user_turn: bool,
) {
    event.at = unix_now();
    event.latency_ms = latency_ms(started.elapsed());
    shared.usage.record_request(event, invalid);
    let _ = shared.spool.append(
        "logs/routing",
        serde_json::to_value(&*event).unwrap_or(Value::Null),
    );
    if user_turn {
        *shared.last_route.write().unwrap_or_else(|p| p.into_inner()) = Some(event.clone());
    }
}

fn observe_success(
    shared: &Shared,
    tier: &TierConfig,
    lane: Option<RouteLane>,
    usage: TurnUsage,
    ms: u64,
) {
    shared.set_tier(&tier.name, Ok(Value::Null), ms);
    let now = Instant::now();
    let mut health = shared
        .route_health
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let provider = health.get_mut(&tier.name);
    // This transport measures full completions. The TTFT ceiling remains
    // independent of full generation time, even on the fast lane.
    provider.observe(true, None, false, usage.cached_tokens, Duration::ZERO, now);
    if let Some(lane) = lane {
        provider.observe_completion_latency(lane, ms, now);
        // The validated assessment arrives later via dialogue::talk.
        provider.observe_lane_outcome(lane, true, None);
    }
}

fn observe_failure(
    shared: &Shared,
    tier: &TierConfig,
    error: &str,
    ms: u64,
    lane: Option<RouteLane>,
) {
    shared.set_tier(&tier.name, Err(format!("request failed: {error}")), ms);
    let mut health = shared
        .route_health
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let provider = health.get_mut(&tier.name);
    provider.observe(false, None, false, None, Duration::ZERO, Instant::now());
    if let Some(lane) = lane {
        provider.observe_lane_outcome(lane, false, None);
    }
}

/// Token accounting from a completion's `usage` block — the same shapes
/// the provider bench records, plus upstream-reported billed cost
/// (`usage.cost_usd`, OrcaRouter's `X-OrcaRouter-Include-Cost` field, or
/// OpenRouter's `usage.cost`).
#[derive(Debug, Default, Clone, Copy)]
pub struct TurnUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    /// Prompt tokens served from the provider's prefix cache (a cache
    /// *read* hit — never a cache write).
    pub cached_tokens: Option<u64>,
    /// Prompt tokens the provider wrote into its prefix cache on this
    /// call (Anthropic `cache_creation_input_tokens`), when reported.
    pub cache_write_tokens: Option<u64>,
    /// Billed cost the upstream reported on the response, when present.
    pub actual_cost_usd: Option<f64>,
}

fn usage_of(body: &Value) -> TurnUsage {
    let usage = &body["usage"];
    let num = |key: &str| usage.get(key).and_then(Value::as_u64);
    let cost = usage
        .get("cost_usd")
        .or_else(|| usage.get("cost"))
        .and_then(Value::as_f64);
    // Cache-read hits, first non-null wins, most specific shape first:
    //   1. OpenAI/Groq `prompt_tokens_details.cached_tokens`
    //   2. Anthropic-compat `cache_read_input_tokens`
    //   3. DeepSeek `prompt_cache_hit_tokens` and the `input_cache_hit`
    //      spelling some compat shims use
    //   4. A bare `usage.cached_tokens` for providers that flatten the
    //      detail object onto the usage record
    // Miss counters (`prompt_cache_miss_tokens`, `input_cache_miss`) are
    // deliberately ignored: they are ordinary prompt tokens, already
    // counted by `prompt_tokens` — `cached_tokens` means *served from
    // cache*, matching `cacheReadTokens` in the RDSH harness.
    let cached_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| num("cache_read_input_tokens"))
        .or_else(|| num("prompt_cache_hit_tokens"))
        .or_else(|| num("input_cache_hit"))
        .or_else(|| num("cached_tokens"));
    TurnUsage {
        prompt_tokens: num("prompt_tokens"),
        completion_tokens: num("completion_tokens"),
        cached_tokens,
        cache_write_tokens: num("cache_creation_input_tokens"),
        actual_cost_usd: cost,
    }
}

/// Cost basis for one served request. Actual billed cost wins; a tier with
/// configured prices yields an estimate; otherwise `None` — an undeclared
/// plan's cost is unknown, not free.
///
/// The upstream cost is untrusted JSON. A negative, NaN or infinite value is
/// not a valid charge: accepting it would either let a malformed reply report
/// `$0` (bypassing the pre-flight estimate) or book a nonsense amount. Such a
/// value is ignored, so the estimate (or `None`) stands instead.
fn cost_of(tier: &TierConfig, usage: &TurnUsage) -> (Option<f64>, Option<&'static str>) {
    if let Some(cost) = usage.actual_cost_usd
        && cost.is_finite()
        && cost >= 0.0
    {
        return (Some(cost), Some("actual"));
    }
    if let (Some(input), Some(output), Some(prompt_tokens), Some(completion_tokens)) = (
        tier.input_usd_per_mtok,
        tier.output_usd_per_mtok,
        usage.prompt_tokens,
        usage.completion_tokens,
    ) {
        let tokens = prompt_tokens as f64 * input + completion_tokens as f64 * output;
        return (Some(tokens / 1e6), Some("estimate"));
    }
    // Missing usage cannot safely be interpreted as zero tokens. The
    // production CostGuard still books its pre-flight upper-bound estimate,
    // while the UI reports the amount as unknown rather than "$0.0000".
    (None, None)
}

fn error_body(message: &str, kind: &str) -> Value {
    json!({"error": {"message": message, "type": kind}})
}

/// Re-express a complete chat completion as an SSE stream.
pub fn to_sse(body: &Value) -> String {
    let id = body
        .get("id")
        .cloned()
        .unwrap_or_else(|| json!("kamimusuhi"));
    let model = body.get("model").cloned().unwrap_or(Value::Null);
    let created = body
        .get("created")
        .cloned()
        .unwrap_or_else(|| json!(unix_now()));
    let message = body
        .pointer("/choices/0/message")
        .cloned()
        .unwrap_or(Value::Null);
    let finish = body
        .pointer("/choices/0/finish_reason")
        .cloned()
        .unwrap_or_else(|| json!("stop"));
    let mut delta = Map::new();
    delta.insert("role".into(), json!("assistant"));
    for key in ["content", "refusal", "reasoning_content", "tool_calls"] {
        if let Some(v) = message.get(key).filter(|v| !v.is_null()) {
            delta.insert(key.into(), v.clone());
        }
    }
    let chunk = |delta: Value, finish: Value| {
        json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": model,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let mut out = String::new();
    for event in [
        chunk(Value::Object(delta), Value::Null),
        chunk(json!({}), finish),
    ] {
        out.push_str("data: ");
        out.push_str(&event.to_string());
        out.push_str("\n\n");
    }
    out.push_str("data: [DONE]\n\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::spool::Spool;
    use kamimusuhi_testkit::http_fixture::{FixtureResponse, FixtureServer};

    fn shared() -> (Shared, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config: Config = serde_json::from_value(json!({
            "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "tiers": [
                {"name": "local", "billing": "local", "base_url": "http://127.0.0.1:9/v1", "model": "tiny",
                 "condition": "small_request", "node_local": true,
                 "privacy_ok_for_private_memory": true, "reasoning_suppression": true},
                {"name": "llm_master", "billing": "local", "base_url": "http://127.0.0.1:9/v1", "model": "big",
                 "privacy_ok_for_private_memory": true, "reasoning_suppression": true},
                {"name": "hai", "billing": "subscription", "base_url": "https://example.invalid/v1", "model": "q",
                 "privacy_ok_for_private_memory": true, "reasoning_suppression": true}
            ]
        }))
        .expect("config");
        let spool = Spool::new(dir.path().join("spool"), "pi").expect("spool");
        (Shared::new(config, spool, 1, None), dir)
    }

    fn names(plan: &[(&TierConfig, String)]) -> Vec<String> {
        plan.iter().map(|(t, _)| t.name.clone()).collect()
    }

    fn test_request(model: &str) -> RouteRequest {
        RouteRequest {
            body: json!({"model": model, "messages":[{"role":"user", "content":"test"}]}),
            local_only: false,
        }
    }

    #[test]
    fn catalog_miss_is_an_exclusion_even_without_an_alternative() {
        let (mut shared, _dir) = shared();
        let body = r#"{"data":[{"id":"other-model"}]}"#;
        let catalog = FixtureServer::always(FixtureResponse::RawHttp {
            response: format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        })
        .unwrap();
        let mut tier = shared.config.tiers[2].clone();
        tier.base_url = catalog.base_url();
        shared.set_tier_probe(&tier.name, crate::probes::probe_tier(&tier), 1);
        shared.set_tier(&tier.name, Ok(Value::Null), 1);
        assert!(!shared.tier_healthy(&tier.name));
        shared.config.tiers = vec![tier];
        let routed = route(&shared, &test_request("auto"));
        assert_eq!(routed.status, 503);
        assert_eq!(
            routed.event.unwrap().skipped[0].reason,
            "configured_model_missing"
        );
        assert_eq!(
            catalog.request_count(),
            1,
            "catalog only, no completion sent"
        );
    }

    #[test]
    fn named_tool_calls_require_a_compatible_route_and_matching_reply() {
        let (mut shared, _dir) = shared();
        let unsuitable = FixtureServer::always(FixtureResponse::ok("text only")).unwrap();
        let good = json!({"model":"tool-model", "choices":[{"message":{"content":"fixture",
            "tool_calls":[{"id":"1","type":"function","function":{"name":"search","arguments":"{}"}}]}}]});
        let (good_url, good_server) = completion_server(good);
        let mut lacks_tools = shared.config.tiers[2].clone();
        lacks_tools.supports_tools = Some(false);
        let mut ignores_choice = shared.config.tiers[1].clone();
        ignores_choice.base_url = unsuitable.base_url();
        let mut supports_tools = shared.config.tiers[2].clone();
        supports_tools.name = "tools".into();
        supports_tools.base_url = good_url;
        shared.config.tiers = vec![lacks_tools, ignores_choice, supports_tools];

        let mut request = test_request("auto");
        request.body["tool_choice"] = json!({"type":"function", "function":{"name":"search"}});
        request.body["tools"] = json!([{"type":"function", "function":{"name":"search"}}]);
        let routed = route(&shared, &request);
        assert_eq!(routed.tier.as_deref(), Some("tools"));
        let event = routed.event.unwrap();
        assert_eq!(event.lane.as_deref(), Some("TOOL_TASK"));
        assert_eq!(event.skipped[0].reason, "tools_unsupported");
        assert_eq!(unsuitable.request_count(), 1);
        assert!(routed.attempts[0].contains("omitted the required tool call"));
        good_server.join().unwrap();
    }

    #[test]
    fn busy_account_is_bypassed_including_its_other_tiers() {
        let (mut shared, _dir) = shared();
        let fallback = FixtureServer::always(FixtureResponse::ok("fallback")).unwrap();
        let mut primary = shared.config.tiers[2].clone();
        primary.prefer_lanes = vec![RouteLane::FastChat];
        let mut alias = primary.clone();
        alias.name = "hai-other".into();
        alias.capacity_group = Some("hai".into());
        let mut backup = shared.config.tiers[1].clone();
        backup.base_url = fallback.base_url();
        shared.config.tiers = vec![primary, alias, backup];
        let limits = shared.config.routing.provider_capacity.get("hai");
        let _held = shared
            .provider_capacity
            .acquire("hai", limits, None)
            .unwrap();
        let routed = route(&shared, &test_request("auto"));
        assert_eq!(routed.status, 200);
        assert_eq!(routed.tier.as_deref(), Some("llm_master"));
        assert_eq!(routed.attempts, ["llm_master:ok"]);
        let event = routed.event.unwrap();
        assert_eq!(event.selection_reason, Some("capacity_fallback"));
        assert_eq!(
            event
                .skipped
                .iter()
                .map(|skip| skip.reason)
                .collect::<Vec<_>>(),
            ["capacity_busy", "capacity_busy"]
        );
    }

    #[test]
    fn upstream_rate_limit_blocks_even_an_explicit_sibling_request() {
        let (mut shared, _dir) = shared();
        let fixture = FixtureServer::always(FixtureResponse::RawHttp { response:
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 10\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
        }).unwrap();
        let mut primary = shared.config.tiers[2].clone();
        primary.base_url = fixture.base_url();
        let mut alias = primary.clone();
        alias.name = "hai-other".into();
        alias.capacity_group = Some("hai".into());
        shared.config.tiers = vec![primary, alias];
        assert_eq!(
            route(&shared, &test_request("hai")).attempts,
            ["hai:HTTP 429"]
        );
        let sibling = route(&shared, &test_request("hai-other"));
        assert!(sibling.attempts.is_empty());
        assert_eq!(
            sibling.event.unwrap().skipped[0].reason,
            "capacity_cooldown"
        );
        assert_eq!(fixture.request_count(), 1);
        assert!(shared.route_health.lock().unwrap().get("hai").is_none());
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
        let date = httpdate::fmt_http_date(now + Duration::from_secs(20));
        assert_eq!(
            retry_after(&[("Retry-After".into(), date)], now),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn account_window_stays_exhausted_across_aliases_and_restart() {
        let (mut shared, dir) = shared();
        let fixture = FixtureServer::always(FixtureResponse::ok("ok")).unwrap();
        let mut primary = shared.config.tiers[2].clone();
        primary.base_url = fixture.base_url();
        let mut alias = primary.clone();
        alias.name = "hai-other".into();
        alias.capacity_group = Some("hai".into());
        shared.config.tiers = vec![primary, alias];
        shared
            .config
            .routing
            .provider_capacity
            .get_mut("hai")
            .unwrap()
            .windows = vec![crate::config::ProviderRequestWindow {
            seconds: 60,
            max_requests: 1,
            max_tokens: None,
            max_cost_usd: None,
        }];
        assert_eq!(route(&shared, &test_request("hai")).status, 200);
        let blocked = |shared: &Shared| {
            let reply = route(shared, &test_request("hai-other"));
            assert_eq!(reply.status, 503);
            assert_eq!(
                reply.event.unwrap().skipped[0].reason,
                "capacity_window_exhausted"
            );
        };
        blocked(&shared);
        let config = shared.config.clone();
        drop(shared);
        let spool = Spool::new(dir.path().join("spool"), "pi").unwrap();
        blocked(&Shared::new(config, spool, 2, None));
        assert_eq!(fixture.request_count(), 1);
    }

    #[test]
    fn explicit_model_failure_does_not_bench_the_configured_model() {
        let (mut shared, _dir) = shared();
        let fixture = FixtureServer::start(vec![
            FixtureResponse::Status { code: 404 },
            FixtureResponse::ok("configured model"),
        ])
        .unwrap();
        let mut tier = shared.config.tiers[2].clone();
        tier.base_url = fixture.base_url();
        shared.config.tiers = vec![tier];
        shared.set_tier("hai", Ok(Value::Null), 1);
        assert_eq!(route(&shared, &test_request("hai/missing")).status, 503);
        assert!(shared.tier_healthy("hai"));
        assert_eq!(route(&shared, &test_request("auto")).status, 200);
        assert_eq!(fixture.request_count(), 2);
    }

    fn completion_failure_fixture(
        first: FixtureResponse,
    ) -> (
        Shared,
        tempfile::TempDir,
        FixtureServer,
        FixtureServer,
        RouteRequest,
    ) {
        let primary = FixtureServer::start(vec![first, FixtureResponse::ok("recovered")]).unwrap();
        let fallback = FixtureServer::always(FixtureResponse::ok("fallback")).unwrap();
        let (mut s, dir) = shared();
        let mut hai = s.config.tiers[2].clone();
        hai.base_url = primary.base_url();
        hai.timeout_secs = 1;
        let mut backup = s.config.tiers[1].clone();
        backup.name = "backup".to_owned();
        backup.base_url = fallback.base_url();
        s.config.tiers = vec![hai, backup];
        for name in ["hai", "backup"] {
            s.set_tier(name, Ok(Value::Null), 1);
        }
        let request = RouteRequest {
            body: json!({"model": "kamimusuhi", "kamimusuhi_route_lane": "DEEP_REASONING",
                "messages": [{"role": "user", "content": "fixture request"}]}),
            local_only: false,
        };
        (s, dir, primary, fallback, request)
    }

    #[test]
    fn slow_nonstream_completion_keeps_total_latency_without_inventing_ttft() {
        let provider = FixtureServer::always(FixtureResponse::Delayed {
            ms: 100,
            content: "fixture answer".to_owned(),
        })
        .expect("fixture");
        let (mut s, _dir) = shared();
        let mut tier = s.config.tiers[2].clone();
        tier.base_url = provider.base_url();
        s.config.tiers = vec![tier];
        // A full nonstream completion deliberately exceeds this test ceiling.
        // It does not reveal when its first content token became available.
        s.config.routing.fast_chat_latency_ceiling_ms = 50;
        s.set_tier("hai", Ok(Value::Null), 1);
        let request = RouteRequest {
            body: json!({"model": "kamimusuhi",
                "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };

        let first = route(&s, &request);
        assert_eq!(first.status, 200);
        let event = first.event.expect("route event");
        assert_eq!(event.lane.as_deref(), Some("FAST_CHAT"));
        assert!(event.latency_ms > s.config.routing.fast_chat_latency_ceiling_ms);
        {
            let health = s.route_health.lock().unwrap();
            let observed = health.get("hai").expect("successful observation");
            assert_eq!(observed.window_requests, 1);
            assert_eq!(observed.window_failures, 0);
            assert!(observed.last_observed_at.is_some());
            assert_eq!(observed.ewma_ttft_ms, None, "nonstream TTFT is unknown");
        }
        assert!(s.tier_healthy("hai"));
        assert_eq!(
            names(&plan(&s, &request).expect("next fast-chat plan")),
            ["hai"]
        );
        let second = route(&s, &request);
        assert_eq!(second.status, 200, "no false fast-chat latency bench");
        assert_eq!(second.tier.as_deref(), Some("hai"));
        assert_eq!(provider.request_count(), 2);
    }

    #[test]
    fn first_completion_timeout_survives_models_probe_until_bounded_retry() {
        let (s, _dir, primary, fallback, request) =
            completion_failure_fixture(FixtureResponse::Silence { ms: 1_100 });
        let first = route(&s, &request);
        assert_eq!(first.status, 200);
        assert_eq!(first.tier.as_deref(), Some("backup"));
        assert_eq!(primary.request_count(), 1);
        assert_eq!(fallback.request_count(), 1);
        assert_eq!(
            s.route_health
                .lock()
                .unwrap()
                .get("hai")
                .unwrap()
                .window_requests,
            1
        );

        // A successful /models probe used to restore the failed completion
        // tier immediately. It must not erase the separate live observation.
        s.set_tier("hai", Ok(json!({"models": 1})), 1);
        assert!(s.tier_healthy("hai"));
        assert_eq!(names(&plan(&s, &request).unwrap()), ["backup"]);
        let second = route(&s, &request);
        assert_eq!(second.tier.as_deref(), Some("backup"));
        assert_eq!(primary.request_count(), 1);
        assert_eq!(fallback.request_count(), 2);

        // Age the live observation instead of waiting a minute. Only the
        // existing failure deadline changes; a models probe is not recovery.
        let retry_after = RouteGate::default().failure_retry_after;
        s.route_health
            .lock()
            .unwrap()
            .get_mut("hai")
            .last_failure_at = Some(Instant::now() - retry_after - Duration::from_secs(1));
        assert!(
            names(&plan(&s, &request).unwrap())
                .iter()
                .any(|name| name == "hai")
        );
        let retried = route(&s, &request);
        assert_eq!(retried.status, 200);
        assert_eq!(retried.tier.as_deref(), Some("hai"));
        assert_eq!(primary.request_count(), 2);
        assert!(
            s.route_health
                .lock()
                .unwrap()
                .get("hai")
                .unwrap()
                .last_failure_at
                .is_none()
        );
    }

    #[test]
    fn a_real_completion_success_clears_the_first_failure_bench_before_expiry() {
        let (s, _dir, primary, _fallback, request) =
            completion_failure_fixture(FixtureResponse::Status { code: 503 });
        assert_eq!(route(&s, &request).tier.as_deref(), Some("backup"));
        s.set_tier("hai", Ok(Value::Null), 1);
        assert_eq!(names(&plan(&s, &request).unwrap()), ["backup"]);
        assert!(
            s.route_health
                .lock()
                .unwrap()
                .get("hai")
                .unwrap()
                .last_failure_at
                .is_some()
        );

        // Explicit operator routing can verify recovery while auto routing
        // remains benched, just as an already in-flight request can succeed.
        let forced = RouteRequest {
            body: json!({"model": "hai", "messages": [{"role": "user", "content": "fixture recovery"}]}),
            local_only: false,
        };
        assert_eq!(route(&s, &forced).status, 200);
        assert_eq!(primary.request_count(), 2);
        assert!(
            s.route_health
                .lock()
                .unwrap()
                .get("hai")
                .unwrap()
                .last_failure_at
                .is_none()
        );
        assert!(
            names(&plan(&s, &request).unwrap())
                .iter()
                .any(|name| name == "hai")
        );
    }

    pub(super) fn completion_server(reply: Value) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let url = format!("http://{}/v1", listener.local_addr().expect("address"));
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept fixture");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).expect("request header") > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().expect("length");
                }
            }
            reader
                .read_exact(&mut vec![0; length])
                .expect("request body");
            let body = reply.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            )
            .expect("reply");
        });
        (url, handle)
    }

    /// Like `completion_server`, but the handle yields the request JSON
    /// the upstream actually received.
    fn capturing_completion_server(reply: Value) -> (String, std::thread::JoinHandle<Value>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let url = format!("http://{}/v1", listener.local_addr().expect("address"));
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept fixture");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).expect("request header") > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().expect("length");
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).expect("request body");
            let body = reply.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            )
            .expect("reply");
            serde_json::from_slice(&request).expect("request JSON")
        });
        (url, handle)
    }

    #[test]
    fn usage_and_cost_are_extracted_for_the_route_event() {
        let body = json!({
            "usage": {
                "prompt_tokens": 1200,
                "completion_tokens": 40,
                "prompt_tokens_details": {"cached_tokens": 512}
            }
        });
        let usage = usage_of(&body);
        assert_eq!(usage.prompt_tokens, Some(1200));
        assert_eq!(usage.completion_tokens, Some(40));
        assert_eq!(usage.cached_tokens, Some(512));
        assert_eq!(usage.actual_cost_usd, None);

        // Upstream-reported billed cost wins over the configured estimate.
        let billed = json!({"usage": {"prompt_tokens": 1, "cost_usd": 0.007}});
        let usage = usage_of(&billed);
        let mut tier = TierConfig {
            name: "t".into(),
            base_url: "http://x/v1".into(),
            model: "m".into(),
            identity_model_aliases: Vec::new(),
            auth_env: None,
            timeout_secs: 1,
            condition: TierCondition::Always,
            node_local: false,
            peer_local_only: false,
            probe_interval_secs: 1,
            billing: Some(crate::config::TierBilling::Metered),
            input_usd_per_mtok: Some(1.0),
            output_usd_per_mtok: Some(2.0),
            privacy_ok_for_private_memory: Some(true),
            zdr_ok: false,
            context_limit_tokens: None,
            approx_tpm_limit: None,
            capacity_group: None,
            supports_tools: None,
            reasoning_suppression: Some(true),
            extra_body: None,
            strip_fields: Vec::new(),
            prefer_lanes: Vec::new(),
            session_header: None,
            min_completion_tokens: None,
        };
        let (cost, kind) = cost_of(&tier, &usage);
        assert_eq!(cost, Some(0.007));
        assert_eq!(kind, Some("actual"));

        // No actual cost → estimate from configured prices.
        let usage = usage_of(&json!({"usage": {"prompt_tokens": 1_000_000,
                                              "completion_tokens": 500_000}}));
        let (cost, kind) = cost_of(&tier, &usage);
        assert_eq!(cost, Some(2.0));
        assert_eq!(kind, Some("estimate"));

        // Missing usage is unknown, never a fabricated zero-dollar turn.
        let missing = usage_of(&json!({"choices": []}));
        let (cost, kind) = cost_of(&tier, &missing);
        assert_eq!(cost, None);
        assert_eq!(kind, None);

        // An undeclared plan reports no cost — never zero.
        tier.input_usd_per_mtok = None;
        let (cost, kind) = cost_of(&tier, &usage);
        assert_eq!(cost, None);
        assert_eq!(kind, None);
    }

    #[test]
    fn usage_of_reads_each_provider_cache_field_shape() {
        // OpenAI/Groq: nested prompt_tokens_details.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 64}}}));
        assert_eq!(u.cached_tokens, Some(64));

        // Anthropic-style compat names: reads are cache hits, creations
        // are writes — never merged into each other.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "cache_read_input_tokens": 80,
            "cache_creation_input_tokens": 20}}));
        assert_eq!(u.cached_tokens, Some(80));
        assert_eq!(u.cache_write_tokens, Some(20));

        // DeepSeek counters, both spellings; the miss counter is input,
        // not a hit, and must not inflate cached_tokens.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "prompt_cache_hit_tokens": 40,
            "prompt_cache_miss_tokens": 60}}));
        assert_eq!(u.cached_tokens, Some(40));
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "input_cache_hit": 30, "input_cache_miss": 70}}));
        assert_eq!(u.cached_tokens, Some(30));

        // A flat usage.cached_tokens is the last-resort shape.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "cached_tokens": 12}}));
        assert_eq!(u.cached_tokens, Some(12));

        // The nested details object wins when several shapes coexist.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 5},
            "cache_read_input_tokens": 9}}));
        assert_eq!(u.cached_tokens, Some(5));

        // Nothing reported → None, never a fabricated zero.
        let u = usage_of(&json!({"usage": {"prompt_tokens": 3}}));
        assert_eq!(u.cached_tokens, None);
        assert_eq!(u.cache_write_tokens, None);
    }

    #[test]
    fn usage_records_invalid_routes_without_upstream_attempts_or_request_body() {
        let (s, _dir) = shared();
        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "nonexistent", "messages": [{"role": "user", "content": "private content"}]}),
                local_only: false,
            },
        );
        assert_eq!(routed.status, 400);
        let history = s.usage.history(10, None);
        let records = history["records"].as_array().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["kind"], "request");
        assert_eq!(records[0]["outcome"], "invalid");
        assert!(!history.to_string().contains("private content"));
    }

    #[test]
    fn usage_records_failed_tier_attempt_and_failed_request_separately() {
        let (s, _dir) = shared();
        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "local", "messages": [{"role": "user", "content": "hi"}]}),
                local_only: true,
            },
        );
        assert_eq!(routed.status, 503);
        let history = s.usage.history(10, None);
        let records = history["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], "request");
        assert_eq!(records[0]["outcome"], "error");
        assert_eq!(records[1]["kind"], "attempt");
        assert_eq!(records[1]["model"], "tiny");
        assert_eq!(records[1]["outcome"], "error");
        assert!(records[1]["cost_usd"].is_null());
        assert!(!history.to_string().contains("127.0.0.1"));
    }

    #[test]
    fn route_decisions_record_their_grounds_and_lane_outcomes() {
        let (url, server) = completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 5}
        }));
        let (mut s, _dir) = shared();
        let mut tier = s.config.tiers[0].clone();
        tier.base_url = url;
        s.config.tiers = vec![tier];
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi",
                         "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 200);
        let event = s
            .last_route
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .expect("route event");
        assert_eq!(event.lane.as_deref(), Some("FAST_CHAT"));
        let grounds = event.grounds.expect("grounds");
        assert_eq!(
            grounds.lane,
            Some(kamimusuhi_runtime::route_gate::RouteLane::FastChat)
        );
        assert_eq!(grounds.reason, RouteReason::Primary);
        assert_eq!(grounds.billing, BillingClass::Local);
        assert!(grounds.privacy_checked);
        assert!(grounds.prompt_tokens > 0);
        assert!(grounds.is_complete(), "{grounds:?}");
        // The same decision is in the routing ledger as machine-readable
        // grounds, so the trace explains itself without replay.
        let dir = s.spool.root().join("logs/routing_ledger").join("pi");
        let mut found = false;
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            for line in text.lines() {
                let record: Value = serde_json::from_str(line).unwrap_or(Value::Null);
                if record["decision"]["grounds"]["lane"].as_str() == Some("FAST_CHAT") {
                    assert_eq!(record["decision"]["grounds"]["reason"], "primary");
                    found = true;
                }
            }
        }
        assert!(found, "grounds reach the routing ledger");
        // Transport success alone is not a passing grade.
        let lane = s
            .route_health
            .lock()
            .unwrap()
            .get("local")
            .expect("lane record")
            .lane_record(kamimusuhi_runtime::route_gate::RouteLane::FastChat);
        assert_eq!(lane.samples, 1);
        assert_eq!(lane.success_rate_bps(), Some(10_000));
        server.join().expect("fixture finished");
    }

    #[test]
    fn usage_records_reported_model_and_excludes_cost_guard_rejections_from_attempts() {
        let (url, server) = completion_server(json!({
            "model": "tiny-version-2026",
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]
        }));
        let (mut s, _dir) = shared();
        s.config.tiers[0].base_url = url;
        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "local"}),
                local_only: true,
            },
        );
        assert_eq!(routed.status, 200);
        assert_eq!(
            routed.body["kamimusuhi_route"]["model"],
            "tiny-version-2026"
        );
        assert_eq!(
            s.usage.history(10, None)["records"][0]["model"],
            "tiny-version-2026"
        );
        server.join().expect("fixture finished");

        let (mut s, _dir) = shared();
        s.config.tiers[0].billing = Some(TierBilling::Metered);
        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "local"}),
                local_only: true,
            },
        );
        assert_eq!(routed.status, 503);
        let history = s.usage.history(10, None);
        let records = history["records"].as_array().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["kind"], "request");
    }

    #[test]
    fn route_metadata_reaches_the_response_body() {
        let (url, server) = completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 5, "cost_usd": 0.001}
        }));
        let (mut s, _dir) = shared();
        let mut tier = s.config.tiers[2].clone();
        tier.base_url = url;
        tier.billing = Some(crate::config::TierBilling::Metered);
        tier.input_usd_per_mtok = Some(1.0);
        tier.output_usd_per_mtok = Some(1.0);
        tier.privacy_ok_for_private_memory = Some(true);
        s.config.tiers = vec![tier];
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi",
                         "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 200);
        let meta = &routed.body["kamimusuhi_route"];
        assert_eq!(meta["tier"], "hai");
        assert_eq!(meta["billing"], "metered");
        assert_eq!(meta["cost_usd"], 0.001);
        assert_eq!(meta["cost_kind"], "actual");
        assert_eq!(meta["prompt_tokens"], 100);
        let event = s
            .last_route
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .expect("route event");
        assert_eq!(event.model.as_deref(), Some("q"));
        assert_eq!(event.billing.as_deref(), Some("metered"));
        assert_eq!(event.cost_usd, Some(0.001));
        let history = s.usage.history(10, None);
        let records = history["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], "request");
        assert_eq!(records[1]["kind"], "attempt");
        assert_eq!(records[1]["cost_kind"], "actual");
        server.join().expect("fixture finished");
    }

    #[test]
    fn metered_missing_usage_reports_the_preflight_estimate() {
        let (url, server) = completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]
        }));
        let (mut s, _dir) = shared();
        let mut tier = s.config.tiers[2].clone();
        tier.base_url = url;
        tier.auth_env = None;
        tier.billing = Some(crate::config::TierBilling::Metered);
        tier.input_usd_per_mtok = Some(1.0);
        tier.output_usd_per_mtok = Some(1.0);
        tier.privacy_ok_for_private_memory = Some(true);
        s.config.tiers = vec![tier];
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi",
                         "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 200);
        let meta = &routed.body["kamimusuhi_route"];
        assert_eq!(meta["cost_kind"], "estimate");
        assert!(meta["cost_usd"].as_f64().is_some_and(|cost| cost > 0.0));
        assert!(
            s.cost_guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .spent_usd()
                > 0.0
        );
        server.join().expect("fixture finished");
    }

    #[test]
    fn response_shapes_keep_content_refusals_and_standard_tool_calls() {
        let completion = |message| json!({"choices": [{"message": message}]});
        assert_eq!(
            response_kind(&completion(json!({"content": "こんにちは"}))),
            Some("content")
        );
        assert_eq!(
            response_kind(&completion(
                json!({"content": null, "refusal": "対応できません"})
            )),
            Some("refusal")
        );
        assert_eq!(
            response_kind(&completion(json!({"content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {
                    "name": "library_search", "arguments": "{\"query\":\"Rust\"}"
                }}
            ]}))),
            Some("tool_calls")
        );
        for message in [
            json!({"content": "", "reasoning_content": "internal reasoning"}),
            json!({"content": " \n\t", "refusal": " ", "tool_calls": []}),
            json!({"content": null, "tool_calls": [{}]}),
            json!({"tool_calls": [{"id": "c", "type": "function", "function": {
                "name": " ", "arguments": "{}"
            }}]}),
        ] {
            assert_eq!(response_kind(&completion(message)), None);
        }
    }

    #[test]
    fn reasoning_only_http_200_falls_back_without_leaking_provider_text() {
        let (bad_url, bad_server) = completion_server(json!({"choices": [{
            "message": {"role": "assistant", "content": " \n",
                        "reasoning_content": "PRIVATE_REASONING"},
            "finish_reason": "PRIVATE_PROVIDER_METADATA"
        }]}));
        let (good_url, good_server) = completion_server(json!({"choices": [{
            "message": {"role": "assistant", "content": "確認できました"},
            "finish_reason": "stop"
        }]}));
        let (mut s, _dir) = shared();
        let mut bad = s.config.tiers[2].clone();
        bad.base_url = bad_url;
        let mut good = s.config.tiers[1].clone();
        good.base_url = good_url;
        s.config.tiers = vec![bad, good];
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi", "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 200);
        assert_eq!(routed.tier.as_deref(), Some("llm_master"));
        assert_eq!(
            routed.body["choices"][0]["message"]["content"],
            "確認できました"
        );
        assert_eq!(routed.attempts.len(), 2);
        assert!(routed.attempts[0].contains("finish_reason=unknown"));
        assert!(!routed.attempts.join(" ").contains("PRIVATE_"));
        assert!(!s.tier_healthy("hai"));
        bad_server.join().expect("bad fixture finished");
        good_server.join().expect("good fixture finished");

        let directory = s.spool.root().join("conversations/pi");
        let log = std::fs::read_dir(directory)
            .expect("conversation log directory")
            .next()
            .expect("conversation log")
            .expect("entry")
            .path();
        let record: Value =
            serde_json::from_str(std::fs::read_to_string(log).expect("read log").trim())
                .expect("record");
        assert_eq!(record["finish_reason"], "stop");
        assert_eq!(record["response_kind"], "content");
    }

    #[test]
    fn finish_reason_metadata_uses_only_known_values() {
        for reason in [
            "stop",
            "length",
            "tool_calls",
            "function_call",
            "content_filter",
        ] {
            assert_eq!(
                completion_finish_reason(&json!({"choices": [{"finish_reason": reason}]})),
                reason
            );
        }
        assert_eq!(completion_finish_reason(&json!({})), "missing");
        assert_eq!(
            completion_finish_reason(&json!({"choices": [{"finish_reason": "private text"}]})),
            "unknown"
        );
    }

    #[test]
    fn prefers_healthy_tiers_in_order_and_recovers() {
        let (s, _dir) = shared();
        let long = "x".repeat(5000);
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi", "messages": [{"role": "user", "content": long}]}),
            local_only: false,
        };
        // Nothing probed yet: try everything eligible (local is not: too long).
        assert_eq!(names(&plan(&s, &req).expect("plan")), ["llm_master", "hai"]);

        s.set_tier("llm_master", Err("probe failed".into()), 1);
        s.set_tier("hai", Ok(Value::Null), 1);
        assert_eq!(
            names(&plan(&s, &req).expect("plan")),
            ["hai"],
            "llm_master down → HAI"
        );

        s.set_tier("llm_master", Ok(Value::Null), 1);
        assert_eq!(
            names(&plan(&s, &req).expect("plan")),
            ["llm_master", "hai"],
            "recovered primary is preferred again"
        );
    }

    #[test]
    fn a_measured_tier_does_not_starve_its_unmeasured_sibling() {
        let (s, _dir) = shared();
        for t in ["llm_master", "hai"] {
            s.set_tier(t, Ok(Value::Null), 1);
        }
        let req = RouteRequest {
            body: json!({"model": "kamimusuhi", "messages": [{"role": "user", "content": "x".repeat(5000)}]}),
            local_only: false,
        };
        // HAI answered first and got a latency sample; llm_master never
        // has. It must still be tried, or it can never earn a sample.
        s.route_health.lock().unwrap().get_mut("hai").observe(
            true,
            Some(1_500),
            false,
            None,
            Duration::from_secs(60),
            Instant::now(),
        );
        assert_eq!(names(&plan(&s, &req).expect("plan")), ["llm_master", "hai"]);
        // Measured slower, it yields to the faster tier of the same band.
        s.route_health
            .lock()
            .unwrap()
            .get_mut("llm_master")
            .observe(
                true,
                Some(3_000),
                false,
                None,
                Duration::from_secs(60),
                Instant::now(),
            );
        assert_eq!(names(&plan(&s, &req).expect("plan")), ["hai", "llm_master"]);
    }

    #[test]
    fn tier_field_adjustments_shape_the_upstream_body() {
        let (s, _dir) = shared();
        let mut tier = s.config.tiers[2].clone();
        tier.strip_fields = vec!["chat_template_kwargs".into(), "model".into()];
        tier.extra_body = serde_json::from_value(json!({
            "reasoning_effort": "low", "temperature": 0.1, "stream": true
        }))
        .unwrap();
        let body = json!({"model": "kamimusuhi", "kamimusuhi_private": true,
                          "chat_template_kwargs": {"enable_thinking": false},
                          "temperature": 0.7, "messages": []});
        let sent = upstream_body(&tier, "gpt-oss-120b", &body, Some(64));
        assert!(sent.get("chat_template_kwargs").is_none());
        assert!(sent.get("kamimusuhi_private").is_none());
        assert_eq!(sent["reasoning_effort"], "low");
        // The client's own value wins; routing-owned fields cannot be
        // stripped or overridden by tier config.
        assert_eq!(sent["temperature"], 0.7);
        assert_eq!(sent["model"], "gpt-oss-120b");
        assert_eq!(sent["stream"], false);
        assert_eq!(sent["max_tokens"], 64);
    }

    #[test]
    fn spec_task_signals_are_stripped_from_the_upstream_body() {
        let (s, _dir) = shared();
        let tier = s.config.tiers[1].clone();
        let body = json!({
            "model": "kamimusuhi",
            "kamimusuhi_complexity": 2,
            "kamimusuhi_zdr_required": true,
            "kamimusuhi_task_kind": "coding",
            "kamimusuhi_task_id": "task-1",
            "kamimusuhi_parent_id": "task-0",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let sent = upstream_body(&tier, "m", &body, None);
        for hint in [
            "kamimusuhi_complexity",
            "kamimusuhi_zdr_required",
            "kamimusuhi_task_kind",
            "kamimusuhi_task_id",
            "kamimusuhi_parent_id",
        ] {
            assert!(sent.get(hint).is_none(), "{hint} leaked upstream");
        }
        assert_eq!(sent["messages"], body["messages"]);
        assert_eq!(sent["model"], "m");
    }

    #[test]
    fn spec_complexity_signal_maps_to_lanes() {
        let (s, _dir) = shared();
        let lane = |body: Value| {
            let tokens = prompt_tokens_est(&body);
            route_lane(
                &s,
                &RouteRequest {
                    body,
                    local_only: false,
                },
                tokens,
            )
        };
        let user = json!({"role": "user", "content": "hi"});
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 0, "messages": [user]})),
            RouteLane::FastChat
        );
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 1, "messages": [user]})),
            RouteLane::FastChat
        );
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 1,
                        "messages": [user, {"role": "tool", "content": "{}"}]})),
            RouteLane::ToolTask
        );
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 2, "messages": [user]})),
            RouteLane::DeepReasoning
        );
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 3, "messages": [user]})),
            RouteLane::DeepReasoning
        );
        // Out-of-range values are ignored, so the request's shape decides.
        assert_eq!(
            lane(json!({"kamimusuhi_complexity": 9,
                        "messages": [{"role": "user", "content": "x".repeat(600)}]})),
            RouteLane::DeepReasoning
        );
    }

    #[test]
    fn a_fast_tier_leads_quick_chat_but_not_long_requests() {
        let (mut s, _dir) = shared();
        let mut fast = s.config.tiers[2].clone();
        fast.name = "cerebras".into();
        fast.billing = Some(crate::config::TierBilling::Metered);
        fast.input_usd_per_mtok = Some(0.25);
        fast.output_usd_per_mtok = Some(0.69);
        fast.privacy_ok_for_private_memory = Some(true);
        fast.prefer_lanes = vec![RouteLane::FastChat];
        s.config.tiers.push(fast);
        for t in ["llm_master", "hai", "cerebras"] {
            s.set_tier(t, Ok(Value::Null), 1);
        }
        let ask = |text: String| RouteRequest {
            body: json!({"model": "kamimusuhi", "messages": [
                {"role": "system", "content": "x".repeat(2_000)},
                {"role": "user", "content": text}]}),
            local_only: false,
        };
        assert_eq!(
            names(&plan(&s, &ask("おはよう".into())).expect("plan"))[0],
            "cerebras"
        );
        let long = plan(&s, &ask("調べて".repeat(100))).expect("plan");
        assert_eq!(names(&long).last().map(String::as_str), Some("cerebras"));
    }

    #[test]
    fn unhinted_requests_are_classified_into_lanes() {
        let (s, _dir) = shared();
        let lane = |body: Value| {
            let tokens = prompt_tokens_est(&body);
            route_lane(
                &s,
                &RouteRequest {
                    body,
                    local_only: false,
                },
                tokens,
            )
        };
        let user = json!({"role": "user", "content": "hi"});
        assert_eq!(lane(json!({"messages": [user]})), RouteLane::FastChat);
        assert_eq!(
            lane(
                json!({"messages": [user, {"role": "assistant", "tool_calls": []},
                                     {"role": "tool", "content": "{}"}]})
            ),
            RouteLane::ToolTask
        );
        assert_eq!(
            lane(json!({"messages": [{"role": "user", "content": "x".repeat(600)}]})),
            RouteLane::DeepReasoning,
            "a long request is substantive work, not quick chat"
        );
        let big = "x".repeat(60_000);
        assert_eq!(
            lane(json!({"messages": [{"role": "user", "content": big}]})),
            RouteLane::MemoryHeavy
        );
        // An explicit hint always wins over the request's shape.
        assert_eq!(
            lane(json!({"kamimusuhi_route_lane": "FAST_CHAT",
                        "messages": [{"role": "tool", "content": "{}"}]})),
            RouteLane::FastChat
        );
        assert_eq!(lane_name(RouteLane::ToolTask), "TOOL_TASK");
    }

    #[test]
    fn route_events_record_the_lane() {
        let (s, _dir) = shared();
        let _ = route(
            &s,
            &RouteRequest {
                body: json!({"model": "no-such-tier", "messages": []}),
                local_only: false,
            },
        );
        assert_eq!(s.last_route.read().unwrap().as_ref().unwrap().lane, None);
        let _ = route(
            &s,
            &RouteRequest {
                body: json!({"model": "kamimusuhi", "kamimusuhi_private": true,
                             "messages": [{"role": "tool", "content": "{}"}]}),
                local_only: true,
            },
        );
        assert_eq!(
            s.last_route
                .read()
                .unwrap()
                .as_ref()
                .unwrap()
                .lane
                .as_deref(),
            Some("LOCAL_CHAT")
        );
    }

    #[test]
    fn small_requests_may_use_local() {
        let (s, _dir) = shared();
        for t in ["local", "llm_master", "hai"] {
            s.set_tier(t, Ok(Value::Null), 1);
        }
        let req = RouteRequest {
            body: json!({"model": "auto", "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        assert_eq!(
            names(&plan(&s, &req).expect("plan")),
            ["local", "llm_master", "hai"]
        );
    }

    #[test]
    fn forced_and_local_only() {
        let (s, _dir) = shared();
        let forced = RouteRequest {
            body: json!({"model": "hai/glm-5.3", "messages": []}),
            local_only: false,
        };
        let p = plan(&s, &forced).expect("plan");
        assert_eq!(p[0].0.name, "hai");
        assert_eq!(p[0].1, "glm-5.3");

        let local = RouteRequest {
            body: json!({"model": "kamimusuhi", "messages": [{"role": "user", "content": "hi"}]}),
            local_only: true,
        };
        assert_eq!(names(&plan(&s, &local).expect("plan")), ["local"]);
        let bad = RouteRequest {
            body: json!({"model": "hai", "messages": []}),
            local_only: true,
        };
        assert!(plan(&s, &bad).is_err());
    }

    #[test]
    fn production_plan_keeps_private_turns_off_untrusted_free_tiers() {
        let (mut s, _dir) = shared();
        let mut free = s.config.tiers[2].clone();
        free.name = "free".to_owned();
        free.billing = Some(crate::config::TierBilling::FreeTier);
        free.privacy_ok_for_private_memory = Some(false);
        free.auth_env = None;
        s.config.tiers.insert(0, free);

        // Long enough to rule out the small-request tier, but a short user
        // message so the turn stays on the FAST_CHAT lane.
        let long = "x".repeat(5_000);
        let private = RouteRequest {
            body: json!({"model": "kamimusuhi",
                         "messages": [{"role": "system", "content": long.clone()},
                                      {"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let private_names = names(&plan(&s, &private).expect("private plan"));
        assert!(!private_names.iter().any(|name| name == "free"));

        let public = RouteRequest {
            body: json!({"model": "kamimusuhi", "kamimusuhi_private": false,
                         "messages": [{"role": "system", "content": long},
                                      {"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        assert_eq!(names(&plan(&s, &public).unwrap()), private_names);
        let mut pinned = test_request("free");
        pinned.body["kamimusuhi_private"] = json!(false);
        assert!(plan(&s, &pinned).is_err());
        pinned.body["model"] = json!("free/alternate");
        assert!(plan(&s, &pinned).is_err());

        // Only the operator can allow public requests.
        s.config.routing.private_by_default = false;
        let public_names = names(&plan(&s, &public).expect("public plan"));
        assert_eq!(public_names.first().map(String::as_str), Some("free"));
        assert!(plan(&s, &pinned).is_ok());
    }

    #[test]
    fn privacy_floor_prevents_dispatch_to_a_public_only_fixture() {
        let (mut s, _dir) = shared();
        let public_only = FixtureServer::always(FixtureResponse::ok("public response")).unwrap();
        let mut tier = s.config.tiers[2].clone();
        tier.base_url = public_only.base_url();
        tier.name = "public".to_owned();
        tier.billing = Some(crate::config::TierBilling::FreeTier);
        tier.privacy_ok_for_private_memory = Some(false);
        s.config.tiers = vec![tier];
        s.set_tier("public", Ok(Value::Null), 1);
        let models = ["auto", "public", "public/other"];
        for model in models {
            let mut request = test_request(model);
            request.body["kamimusuhi_private"] = json!(false);
            let denied = route(&s, &request);
            assert!(denied.attempts.is_empty(), "{model}");
            assert_ne!(denied.status, 200);
        }
        assert_eq!(public_only.request_count(), 0);

        // Opting out of the default does not relax a per-request restriction.
        s.config.routing.private_by_default = false;
        for model in models {
            let mut request = test_request(model);
            assert!(plan(&s, &request).is_ok(), "omitted flag on {model}");
            for flag in [json!(true), json!("false"), Value::Null, json!(0)] {
                request.body["kamimusuhi_private"] = flag;
                assert!(plan(&s, &request).is_err());
                assert_ne!(route(&s, &request).status, 200);
            }
            request.body["kamimusuhi_private"] = json!(false);
            request.body["kamimusuhi_zdr_required"] = json!(true);
            assert!(plan(&s, &request).is_err());
            assert_ne!(route(&s, &request).status, 200);
        }
        assert_eq!(public_only.request_count(), 0);

        // The very same upstream must be reachable when both policies allow it.
        for model in models {
            let mut request = test_request(model);
            request.body["kamimusuhi_private"] = json!(false);
            assert_eq!(route(&s, &request).status, 200, "{model}");
        }
        assert_eq!(public_only.request_count(), models.len());
    }

    #[test]
    fn production_cost_guard_blocks_expensive_metered_call_before_network() {
        let (mut s, _dir) = shared();
        let mut paid = s.config.tiers[2].clone();
        paid.name = "paid".to_owned();
        paid.base_url = "http://127.0.0.1:9/v1".to_owned();
        paid.auth_env = None;
        paid.billing = Some(crate::config::TierBilling::Metered);
        paid.input_usd_per_mtok = Some(1_000.0);
        paid.output_usd_per_mtok = Some(1_000.0);
        paid.privacy_ok_for_private_memory = Some(true);
        s.config.tiers = vec![paid];
        s.set_tier("paid", Ok(Value::Null), 1);

        let req = RouteRequest {
            body: json!({"model": "kamimusuhi",
                         "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 503);
        assert!(
            routed
                .attempts
                .iter()
                .any(|attempt| attempt.contains("cost guard:"))
        );
        assert!(
            s.tier_healthy("paid"),
            "budget rejection is policy, not provider health failure"
        );
        assert!(s.route_health.lock().unwrap().get("paid").is_none());
        assert_eq!(names(&plan(&s, &req).expect("still eligible")), ["paid"]);
        assert_eq!(
            s.cost_guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .spent_usd(),
            0.0,
            "blocked call never reaches the network and spends nothing"
        );
    }

    /// The guard must price the body the provider receives. An
    /// `extra_body` output cap larger than the estimate priced would
    /// otherwise be sent under the cheaper estimate.
    #[test]
    fn metered_extra_body_output_cap_is_priced_and_refused_before_sending() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let url = format!("http://{}/v1", listener.local_addr().expect("address"));
        let (mut s, _dir) = shared();
        let mut paid = s.config.tiers[2].clone();
        paid.name = "paid".to_owned();
        paid.base_url = url;
        paid.billing = Some(TierBilling::Metered);
        paid.input_usd_per_mtok = Some(0.0);
        paid.output_usd_per_mtok = Some(2.0);
        paid.privacy_ok_for_private_memory = Some(true);
        paid.extra_body = serde_json::from_value(json!({"max_completion_tokens": 100_000}))
            .expect("extra_body map");
        s.config.tiers = vec![paid];
        s.set_tier("paid", Ok(Value::Null), 1);

        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "kamimusuhi",
                             "messages": [{"role": "user", "content": "hi"}]}),
                local_only: false,
            },
        );
        // 100k output tokens at $2/M is a $0.20 worst case — over the
        // $0.02 request cap even though the client sent no limit at all.
        assert_eq!(routed.status, 503);
        assert!(
            routed
                .attempts
                .iter()
                .any(|attempt| attempt.contains("cost guard:"))
        );
        assert!(
            s.tier_healthy("paid"),
            "budget rejection is policy, not provider health failure"
        );
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        assert!(
            listener.accept().is_err(),
            "a refused call must never reach the provider"
        );
        assert_eq!(
            s.cost_guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .spent_usd(),
            0.0
        );
    }

    #[test]
    fn invalid_metered_output_caps_never_reach_the_provider() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let (s, _dir) = shared();
        let mut paid = s.config.tiers[2].clone();
        paid.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        paid.timeout_secs = 1;
        paid.billing = Some(TierBilling::Metered);
        paid.input_usd_per_mtok = Some(0.0);
        paid.output_usd_per_mtok = Some(2.0);
        for key in ["max_tokens", "max_completion_tokens"] {
            for invalid in [
                json!(null),
                json!(0),
                json!(-1),
                json!("256"),
                json!(1.5),
                json!(u64::MAX),
            ] {
                paid.extra_body = Some(Map::from_iter([(key.to_owned(), invalid)]));
                let body = json!({"messages": [{"role": "user", "content": "hi"}]});
                assert!(matches!(call_tier_guarded(&s, &paid, "q", &body),
                    Err(error) if error.starts_with("cost guard: invalid ")));
            }
        }
        assert!(matches!(listener.accept(), Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock));
        assert_eq!(s.cost_guard.lock().unwrap().spent_usd(), 0.0);
    }

    #[test]
    fn accepted_peer_snapshot_is_forwarded_and_vendor_body_is_clean() {
        let reply = json!({"choices":[{"message":{"content":"ok"}}]});
        let (url, server) = capturing_completion_server(reply.clone());
        let (mut s, _dir) = shared();
        s.config.peers = serde_json::from_value(json!([{
            "id":"peer", "role":"cognition", "url":url
        }]))
        .unwrap();
        let mut tier = s.config.tiers[0].clone();
        tier.base_url = url.clone();
        tier.peer_local_only = true;
        let base = crate::identity::canonical_endpoint(&url).unwrap();
        let pins = json!({base: format!("sha256:{}", "a".repeat(64))});
        let body = json!({"messages":[], "kamimusuhi_identity_pins":pins});
        call_tier_guarded(&s, &tier, "kamimusuhi", &body).unwrap();
        assert_eq!(server.join().unwrap()["kamimusuhi_identity_pins"], pins);
        let missing = json!({"messages":[], "kamimusuhi_identity_pins":{}});
        assert_eq!(
            call_tier_guarded(&s, &tier, "kamimusuhi", &missing)
                .err()
                .unwrap(),
            "IDENTITY_PEER_UNVERIFIED"
        );

        let (vendor_url, vendor) = capturing_completion_server(reply);
        tier.base_url = vendor_url;
        tier.peer_local_only = false;
        call_tier_guarded(&s, &tier, "model", &body).unwrap();
        assert!(
            vendor
                .join()
                .unwrap()
                .get("kamimusuhi_identity_pins")
                .is_none()
        );
    }

    #[test]
    fn stripped_metered_output_cap_is_replaced_before_pricing() {
        let (url, server) = capturing_completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]
        }));
        let (s, _dir) = shared();
        let mut paid = s.config.tiers[2].clone();
        paid.base_url = url;
        paid.billing = Some(TierBilling::Metered);
        paid.input_usd_per_mtok = Some(0.0);
        paid.output_usd_per_mtok = Some(2.0);
        paid.strip_fields = vec!["max_tokens".to_owned()];
        paid.extra_body = serde_json::from_value(json!({"max_completion_tokens": 256})).unwrap();
        let result = call_tier_guarded(
            &s,
            &paid,
            "q",
            &json!({
                "max_tokens": 100_000,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap();
        let sent = server.join().unwrap();
        assert!(sent.get("max_tokens").is_none());
        assert_eq!(sent["max_completion_tokens"], 256);
        assert_eq!(result.cost_usd, Some(256.0 * 2.0 / 1e6));
    }

    /// A permitted `extra_body` cap is sent as configured, and the cost
    /// recorded is the estimate for that exact sent body.
    #[test]
    fn metered_extra_body_cap_within_budget_is_sent_and_charged_as_priced() {
        let (url, server) = capturing_completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]
        }));
        let (mut s, _dir) = shared();
        let mut paid = s.config.tiers[2].clone();
        paid.name = "paid".to_owned();
        paid.base_url = url;
        paid.billing = Some(TierBilling::Metered);
        paid.input_usd_per_mtok = Some(0.0);
        paid.output_usd_per_mtok = Some(2.0);
        paid.privacy_ok_for_private_memory = Some(true);
        paid.extra_body =
            serde_json::from_value(json!({"max_completion_tokens": 256})).expect("extra_body map");
        s.config.tiers = vec![paid];
        s.set_tier("paid", Ok(Value::Null), 1);

        let routed = route(
            &s,
            &RouteRequest {
                body: json!({"model": "kamimusuhi",
                             "messages": [{"role": "user", "content": "hi"}]}),
                local_only: false,
            },
        );
        assert_eq!(routed.status, 200);
        let sent = server.join().expect("fixture finished");
        assert_eq!(sent["max_completion_tokens"], 256);
        assert_eq!(sent["model"], "q");
        let event = routed.event.expect("route event");
        assert_eq!(event.cost_kind.as_deref(), Some("estimate"));
        let priced = 256.0 * 2.0 / 1e6;
        assert!(
            (event.cost_usd.expect("cost") - priced).abs() < 1e-9,
            "recorded cost must price the sent 256-token cap, not the client body"
        );
    }

    #[test]
    fn failing_tiers_fall_through_to_503() {
        let (s, _dir) = shared();
        let req = RouteRequest {
            body: json!({"model": "llm_master", "messages": [{"role": "user", "content": "hi"}]}),
            local_only: false,
        };
        let routed = route(&s, &req);
        assert_eq!(routed.status, 503);
        assert!(!s.tier_healthy("llm_master"));
    }

    #[test]
    fn sse_carries_content() {
        let sse = to_sse(
            &json!({"id": "x", "choices": [{"message": {"role": "assistant", "content": "やあ"}, "finish_reason": "stop"}]}),
        );
        assert!(sse.contains("やあ"));
        assert!(sse.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn sse_preserves_refusal_without_promoting_reasoning() {
        let sse = to_sse(&json!({"choices": [{"message": {
            "role": "assistant", "content": null, "refusal": "対応できません",
            "reasoning_content": "internal reasoning"
        }, "finish_reason": "stop"}]}));
        let chunk: Value = serde_json::from_str(
            sse.lines()
                .next()
                .expect("chunk")
                .strip_prefix("data: ")
                .expect("SSE data"),
        )
        .expect("JSON chunk");
        assert_eq!(chunk["choices"][0]["delta"]["refusal"], "対応できません");
        assert!(chunk["choices"][0]["delta"].get("content").is_none());
    }
}

/// Wave 2 invariants: untrusted upstream cost and missing usage never
/// reduce what the local budget books.
#[cfg(test)]
mod wave2_pbt {
    use super::tests::completion_server;
    use super::*;
    use crate::config::Config;
    use crate::spool::Spool;
    use proptest::prelude::*;

    fn shared_with_tier(tier_json: Value) -> (Shared, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config: Config = serde_json::from_value(json!({
            "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "tiers": [tier_json],
        }))
        .expect("config");
        let spool = Spool::new(dir.path().join("spool"), "pi").expect("spool");
        (Shared::new(config, spool, 1, None), dir)
    }

    fn base_tier() -> TierConfig {
        let (s, _dir) = shared_with_tier(json!({
            "name": "metered", "billing": "metered", "base_url": "http://127.0.0.1:9/v1",
            "model": "m", "privacy_ok_for_private_memory": true,
        }));
        s.config.tiers[0].clone()
    }

    fn usage(prompt: Option<u64>, completion: Option<u64>, actual: Option<f64>) -> TurnUsage {
        TurnUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            actual_cost_usd: actual,
            ..TurnUsage::default()
        }
    }

    fn bad_upstream_cost() -> impl Strategy<Value = f64> {
        prop_oneof![
            -1.0e9f64..-f64::MIN_POSITIVE,
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(f64::NEG_INFINITY),
        ]
    }

    fn optional_tokens() -> impl Strategy<Value = Option<u64>> {
        proptest::option::of(0u64..2_000_000)
    }

    fn optional_price() -> impl Strategy<Value = Option<f64>> {
        proptest::option::of(0.0f64..100.0)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn negative_nan_or_infinite_upstream_cost_is_never_reported_as_actual(
            cost in bad_upstream_cost(),
            prompt in optional_tokens(),
            completion in optional_tokens(),
            input in optional_price(),
            output in optional_price(),
        ) {
            let mut tier = base_tier();
            tier.input_usd_per_mtok = input;
            tier.output_usd_per_mtok = output;
            let (reported, kind) = cost_of(&tier, &usage(prompt, completion, Some(cost)));
            prop_assert_ne!(kind, Some("actual"));
            if let Some(value) = reported {
                prop_assert!(value.is_finite() && value >= 0.0, "booked {value}");
            }
            // With no token-priced basis there is nothing to book, so the
            // caller falls back to the pre-flight estimate (never $0).
            let priced = input.is_some()
                && output.is_some()
                && prompt.is_some()
                && completion.is_some();
            if !priced {
                prop_assert_eq!(reported, None);
            }
        }

        #[test]
        fn valid_upstream_cost_is_taken_as_reported(cost in 0.0f64..1.0e6) {
            let mut tier = base_tier();
            tier.input_usd_per_mtok = Some(1.0);
            tier.output_usd_per_mtok = Some(1.0);
            let got = cost_of(&tier, &usage(Some(1), Some(1), Some(cost)));
            prop_assert_eq!(got, (Some(cost), Some("actual")));
        }

        #[test]
        fn missing_tokens_never_report_some_zero(
            prompt in optional_tokens(),
            completion in optional_tokens(),
            input in optional_price(),
            output in optional_price(),
        ) {
            prop_assume!(prompt.is_none() || completion.is_none());
            let mut tier = base_tier();
            tier.input_usd_per_mtok = input;
            tier.output_usd_per_mtok = output;
            let (reported, kind) = cost_of(&tier, &usage(prompt, completion, None));
            prop_assert_eq!(reported, None);
            prop_assert_eq!(kind, None);
        }
    }

    /// A metered call that fails (connection refused) still charges the
    /// pre-flight upper-bound estimate to the local budget.
    #[test]
    fn failed_metered_call_books_the_preflight_estimate() {
        let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(8));
        runner
            .run(&(1usize..3000), |chars| {
                let (s, _dir) = shared_with_tier(json!({
                    "name": "metered", "billing": "metered", "base_url": "http://127.0.0.1:9/v1",
                    "model": "m", "auth_env": null, "privacy_ok_for_private_memory": true,
                    "input_usd_per_mtok": 1.0, "output_usd_per_mtok": 2.0,
                }));
                let tier = s.config.tiers[0].clone();
                let body = json!({"model": "kamimusuhi",
                    "messages": [{"role": "user", "content": "x".repeat(chars)}]});
                prop_assert!(call_tier_guarded(&s, &tier, "m", &body).is_err());
                let upstream = upstream_body(
                    &tier,
                    "m",
                    &body,
                    Some(s.config.routing.max_completion_tokens_for_cost),
                );
                let guard = s.cost_guard.lock().unwrap_or_else(|p| p.into_inner());
                let expected = guard
                    .estimate(
                        Some((1.0, 2.0)),
                        prompt_tokens_est(&upstream),
                        completion_tokens_for_cost(&s, &upstream).expect("cap"),
                    )
                    .expect("priced");
                prop_assert!(expected > 0.0);
                prop_assert!((guard.spent_usd() - expected).abs() < 1e-12);
                Ok(())
            })
            .unwrap();
    }

    /// A successful metered reply whose upstream `cost_usd` is negative is
    /// priced from its own token counts, not from the negative value.
    #[test]
    fn negative_upstream_cost_on_a_metered_reply_is_not_booked() {
        let (url, server) = completion_server(json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 50, "cost_usd": -5.0},
        }));
        let (s, _dir) = shared_with_tier(json!({
            "name": "metered", "billing": "metered", "base_url": url,
            "model": "m", "auth_env": null, "privacy_ok_for_private_memory": true,
            "input_usd_per_mtok": 1.0, "output_usd_per_mtok": 1.0,
        }));
        let tier = s.config.tiers[0].clone();
        let body = json!({"model": "kamimusuhi", "messages": [{"role": "user", "content": "hi"}]});
        let reply = call_tier_guarded(&s, &tier, "m", &body).expect("reply");
        server.join().expect("fixture finished");
        assert_eq!(reply.cost_kind, Some("estimate"));
        let booked = reply.cost_usd.expect("priced");
        assert!((booked - 150.0 / 1e6).abs() < 1e-12, "booked {booked}");
        assert!(
            (s.cost_guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .spent_usd()
                - booked)
                .abs()
                < 1e-12
        );
    }

    #[test]
    fn upstream_body_enforces_min_completion_tokens_floor() {
        let (s, _dir) = shared_with_tier(json!({
            "name": "opencode_go", "billing": "subscription", "base_url": "http://127.0.0.1:1/v1",
            "model": "deepseek-v4.1-flash", "auth_env": null, "min_completion_tokens": 2048
        }));
        let tier = &s.config.tiers[0];
        let small = upstream_body(
            tier,
            "deepseek-v4.1-flash",
            &json!({"model": "opencode_go", "max_tokens": 256, "messages": []}),
            None,
        );
        assert_eq!(small["max_tokens"], 2048);

        let large = upstream_body(
            tier,
            "deepseek-v4.1-flash",
            &json!({"model": "opencode_go", "max_tokens": 4096, "messages": []}),
            None,
        );
        assert_eq!(large["max_tokens"], 4096);

        let omitted = upstream_body(
            tier,
            "deepseek-v4.1-flash",
            &json!({"model": "opencode_go", "messages": []}),
            None,
        );
        assert_eq!(omitted["max_tokens"], 2048);
    }
}

//! Shared, in-memory view of the node and its surroundings.
//!
//! Probe threads write here; the HTTP server and router only read. Nothing
//! in this module performs I/O.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use kamimusuhi_runtime::provider_bench::{CostCaps, CostGuard};
use kamimusuhi_runtime::route_gate::ProviderStateBook;

use serde::Serialize;
use serde_json::{Value, json};

use crate::config::Config;
use crate::spool::{Spool, SyncReport};
use crate::util::{iso8601, unix_now};

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProbeResult {
    pub healthy: bool,
    pub checked_at: u64,
    pub last_ok: u64,
    pub latency_ms: u64,
    pub consecutive_failures: u32,
    pub error: Option<String>,
    /// Verified completion successes observed by the router.
    pub completed_ok: u64,
    /// EWMA of verified full-completion latency (ms).
    pub completion_ewma_ms: f64,
    /// Last 32 verified completion latencies (not rendered directly).
    #[serde(skip)]
    completion_latencies: VecDeque<u64>,
    /// Probe-specific payload (peer health document, balance, GPU list…).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub detail: Value,
}

impl ProbeResult {
    pub fn record(&mut self, outcome: Result<Value, String>, latency_ms: u64) {
        let now = unix_now();
        self.checked_at = now;
        self.latency_ms = latency_ms;
        match outcome {
            Ok(detail) => {
                self.healthy = true;
                self.last_ok = now;
                self.consecutive_failures = 0;
                self.error = None;
                self.detail = detail;
            }
            Err(error) => {
                self.healthy = false;
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.error = Some(error);
            }
        }
    }

    /// Add one verified completion to the lightweight latency ring. This is
    /// a real upstream completion, not a `/models` probe: callers only
    /// record after a usable response was accepted.
    pub fn observe_completion(&mut self, latency_ms: u64) {
        self.completed_ok = self.completed_ok.saturating_add(1);
        let sample = latency_ms as f64;
        self.completion_ewma_ms = if self.completion_latencies.is_empty() {
            sample
        } else {
            // 0.3 gives recent completions meaningful weight without letting
            // one slow response dominate the routing tie-breaker.
            0.3 * sample + 0.7 * self.completion_ewma_ms
        };
        if self.completion_latencies.len() >= 32 {
            self.completion_latencies.pop_front();
        }
        self.completion_latencies.push_back(latency_ms);
    }

    pub fn completion_ewma(&self) -> Option<f64> {
        (self.completed_ok > 0).then_some(self.completion_ewma_ms)
    }

    pub fn latency_p50_ms(&self) -> u64 {
        percentile(&self.completion_latencies, 50)
    }

    pub fn latency_p90_ms(&self) -> u64 {
        percentile(&self.completion_latencies, 90)
    }

    pub fn completion_samples(&self) -> usize {
        self.completion_latencies.len()
    }

    fn view(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut value {
            let stamp = |t: u64| {
                if t == 0 {
                    Value::Null
                } else {
                    Value::String(iso8601(t))
                }
            };
            map.insert("checked_at".into(), stamp(self.checked_at));
            map.insert("last_ok".into(), stamp(self.last_ok));
        }
        value
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncState {
    pub last_run: u64,
    pub last_success: u64,
    pub in_progress_since: u64,
    pub last: SyncReport,
    pub total_delivered_files: u64,
}

/// What one routed request did: which tier answered, at what cost basis.
/// Token/cost fields are `None` when the upstream did not report them —
/// an unknown cost is never rendered as zero.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RouteEvent {
    pub at: u64,
    /// Route-gate lane of an auto-routed request (`FAST_CHAT`, `TOOL_TASK`,
    /// ...); `None` for an explicitly forced tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub tier: Option<String>,
    /// Upstream model that served the request.
    pub model: Option<String>,
    /// The tier's declared billing class (`local`/`subscription`/
    /// `free_tier`/`metered`); `None` = undeclared.
    pub billing: Option<String>,
    pub attempts: Vec<String>,
    /// Candidates rejected by local policy, health or capacity before dispatch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<RouteSkip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_reason: Option<&'static str>,
    /// Why the selected candidate stood where it did: lane, billing rank,
    /// privacy check, prompt size, health snapshot and the provider's
    /// per-lane record. Recorded at decision time; never used to reorder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grounds: Option<kamimusuhi_runtime::route_gate::RouteGrounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<ProviderAdmission>,
    pub latency_ms: u64,
    pub ok: bool,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    /// Prompt tokens served from an upstream prefix cache, when reported.
    pub cached_tokens: Option<u64>,
    /// Prompt tokens the upstream wrote into its prefix cache on this
    /// request, when reported.
    pub cache_write_tokens: Option<u64>,
    /// USD this request cost — actual when the provider billed and said
    /// so, estimate when computed from configured prices.
    pub cost_usd: Option<f64>,
    /// `actual` | `estimate`; absent when `cost_usd` is.
    pub cost_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteSkip {
    pub tier: String,
    pub reason: &'static str,
}

pub use crate::provider_capacity::{Admission as ProviderAdmission, CapacityPeek};

pub struct Shared {
    pub config: Config,
    /// Serializes worktree validation, continuation and application on this node.
    pub workspace_mutation: Mutex<()>,
    pub started: u64,
    pub boot_epoch: u64,
    pub spool: std::sync::Arc<Spool>,
    pub token: Option<String>,
    pub tiers: RwLock<BTreeMap<String, ProbeResult>>,
    pub peers: RwLock<BTreeMap<String, ProbeResult>>,
    /// Address each peer last answered on (see `PeerConfig::alt_urls`).
    pub peer_urls: RwLock<BTreeMap<String, String>>,
    pub nas: RwLock<ProbeResult>,
    pub sync: RwLock<SyncState>,
    pub account: RwLock<Option<ProbeResult>>,
    pub gpu: RwLock<Option<ProbeResult>>,
    pub kcore: RwLock<Value>,
    pub cognition: RwLock<Value>,
    /// Latest read-only memory stall signal (see memory_stall.rs).
    pub memory_stall: RwLock<Value>,
    pub(crate) memory_cache: Mutex<crate::memory::ReportCache>,
    pub snapshot: RwLock<Value>,
    pub last_route: RwLock<Option<RouteEvent>>,
    /// Bounded local usage history, independent of the NAS delivery spool.
    pub usage: crate::usage::UsageStore,
    /// Live request observations consumed by the shared RouteGate. Shared
    /// with the task plane so agent-lane outcomes land in the same book.
    pub route_health: std::sync::Arc<Mutex<ProviderStateBook>>,
    pub(crate) provider_capacity: crate::provider_capacity::ProviderCapacity,
    /// Persistent production spend guard. Metered calls hold this lock for
    /// the duration of the call so concurrent fallbacks cannot overbook a cap.
    pub cost_guard: Mutex<CostGuard>,
    pub requests: AtomicU64,
    pub mcp: Vec<std::sync::Arc<crate::mcp::McpServer>>,
    pub approvals: crate::approvals::ApprovalQueue,
    pub tasks: std::sync::Arc<crate::tasks::TaskBoard>,
    /// Durable node-task queue (`current_state/delegations.sqlite`):
    /// outbound delegations and inbound peer tasks (see delegation.rs).
    pub delegations: crate::delegation::DelegationStore,
    /// Explicit per-turn attribution, independent of other active subjects.
    pub(crate) turns: Mutex<BTreeMap<String, crate::turn_routes::TurnRoutes>>,
    pub jobs: crate::jobs::JobStatus,
    /// External agent harnesses (`None` when this node has none).
    pub task_plane: Option<std::sync::Arc<crate::task_orchestrator::TaskPlane>>,
    /// The commitment engine: durable goals pursued across restarts.
    pub commitments: crate::commitments::Commitments,
    /// Sister-to-sister messaging between this node's individual and the
    /// individuals hosted on peer nodes.
    pub intercom: crate::intercom::Intercom,
    /// Per-subject persistent `chat --quiet` children serving dialogue
    /// turns (see dialogue_host.rs). Sized from `dialogue` config; an
    /// unconfigured dialogue still gets an empty pool.
    pub dialogue_hosts: crate::dialogue_host::HostPool,
    /// Social Embodiment coordinator (policy gate, outbox, supervisor, persistence).
    pub social: crate::social::SocialEngine,
    /// Personal newspaper feed engine (brief, scheduled/on-demand authoring, reactions).
    pub feed: crate::feed::FeedEngine,
}

fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Nearest-rank percentile over at most 32 samples. Empty yields 0, which
/// sorts unmeasured tiers first without pretending a latency was observed.
fn percentile(samples: &VecDeque<u64>, percent: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted: Vec<u64> = samples.iter().copied().collect();
    sorted.sort_unstable();
    let index = (percent * sorted.len() / 100).min(sorted.len() - 1);
    sorted[index]
}

impl Shared {
    pub fn new(config: Config, spool: Spool, boot_epoch: u64, token: Option<String>) -> Self {
        let cost_guard = CostGuard::new(
            CostCaps {
                request_usd: config.routing.max_request_cost_usd,
                session_usd: config.routing.max_session_cost_usd,
                daily_usd: config.routing.max_daily_cost_usd,
                monthly_usd: config.routing.max_monthly_cost_usd,
            },
            Some(
                config
                    .paths
                    .current_state()
                    .join("routing-cost-ledger.json"),
            ),
        );
        let tiers = config
            .tiers
            .iter()
            .map(|t| (t.name.clone(), ProbeResult::default()))
            .collect();
        let peers = config
            .peers
            .iter()
            .map(|p| (p.id.clone(), ProbeResult::default()))
            .collect();
        let mcp = config
            .mcp_servers
            .iter()
            .map(|c| {
                std::sync::Arc::new(crate::mcp::McpServer::new(
                    c.clone(),
                    config.paths.cache().join("mcp"),
                ))
            })
            .collect();
        let approvals = crate::approvals::ApprovalQueue::load(
            config.paths.current_state().join("approvals.json"),
        );
        // Chat lanes and agent lanes share one health book: the router
        // records chat outcomes, the task plane records per-lane task
        // outcomes, and both are read (never reordered by) the route gate.
        let route_health = std::sync::Arc::new(Mutex::new(ProviderStateBook::default()));
        Self {
            workspace_mutation: Mutex::new(()),
            usage: crate::usage::UsageStore::open(
                config.paths.current_state().join("usage.sqlite"),
            ),
            provider_capacity: crate::provider_capacity::ProviderCapacity::new(
                config
                    .paths
                    .current_state()
                    .join("provider-capacity.sqlite"),
            ),
            mcp,
            approvals,
            tasks: std::sync::Arc::new(crate::tasks::TaskBoard::load(
                config.paths.current_state().join("tasks.json"),
            )),
            delegations: crate::delegation::DelegationStore::open(
                &config.paths.current_state().join("delegations.sqlite"),
            ),
            task_plane: config.task_plane.as_ref().map(|plane| {
                std::sync::Arc::new(
                    crate::task_orchestrator::TaskPlane::new(plane.clone(), &config.paths)
                        .with_route_health(std::sync::Arc::clone(&route_health)),
                )
            }),
            commitments: crate::commitments::Commitments::load(
                config.paths.current_state().join("commitments.json"),
                config.commitments.clone(),
            ),
            intercom: crate::intercom::Intercom::load(
                config.paths.current_state().join("intercom.json"),
                config.intercom.clone(),
                config.node.id.clone(),
            ),
            social: crate::social::SocialEngine::load(
                config.paths.current_state().join("social.json"),
                config.social.clone(),
            ),
            feed: crate::feed::FeedEngine::load(config.paths.current_state().join("feed.json")),
            dialogue_hosts: crate::dialogue_host::HostPool::new(
                Duration::from_secs(
                    config
                        .dialogue
                        .as_ref()
                        .map(|d| d.session_idle_secs)
                        .unwrap_or(1800),
                ),
                config.dialogue.as_ref().map(|d| d.host_max).unwrap_or(8),
            ),
            turns: std::sync::Mutex::new(BTreeMap::new()),
            jobs: crate::jobs::JobStatus::default(),
            config,
            started: unix_now(),
            boot_epoch,
            spool: std::sync::Arc::new(spool),
            token,
            tiers: RwLock::new(tiers),
            peers: RwLock::new(peers),
            peer_urls: RwLock::new(BTreeMap::new()),
            nas: RwLock::new(ProbeResult::default()),
            sync: RwLock::new(SyncState::default()),
            account: RwLock::new(None),
            gpu: RwLock::new(None),
            kcore: RwLock::new(json!({"state": "disabled"})),
            cognition: RwLock::new(json!({"state": "disabled"})),
            memory_stall: RwLock::new(json!({"state": "disabled"})),
            memory_cache: Mutex::default(),
            snapshot: RwLock::new(Value::Null),
            last_route: RwLock::new(None),
            route_health,
            cost_guard: Mutex::new(cost_guard),
            requests: AtomicU64::new(0),
        }
    }

    pub fn begin_turn(&self, turn: &str) {
        self.turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(turn.to_owned(), Default::default());
    }

    /// Legacy callers only need to know whether a turn made a request.
    pub fn end_turn(&self, turn: &str) -> Option<RouteEvent> {
        self.take_turn_routes(turn).last()
    }

    pub(crate) fn take_turn_routes(&self, turn: &str) -> crate::turn_routes::TurnRoutes {
        self.turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(turn)
            .unwrap_or_default()
    }

    /// The turn a request belongs to: the one its `X-Kamimusuhi-Turn`
    /// header names when that turn is in progress. Without the header
    /// (an older runtime binary, a non-loopback persona URL) the request is
    /// attributed only when exactly one turn is running — never guessed
    /// between concurrent ones.
    pub fn turn_for(&self, header: Option<&str>) -> Option<String> {
        let turns = self.turns.lock().unwrap_or_else(|p| p.into_inner());
        match header {
            Some(turn) => turns.contains_key(turn).then(|| turn.to_owned()),
            None if turns.len() == 1 => turns.keys().next().cloned(),
            None => None,
        }
    }

    pub(crate) fn record_turn_route(
        &self,
        turn: &str,
        event: RouteEvent,
        marker: Option<&str>,
        body: &Value,
    ) {
        if let Some(slot) = self
            .turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(turn)
        {
            slot.push(event, marker, body);
        }
    }

    /// The address to use for `peer`: the one that last answered its
    /// health probe, else its primary `url`.
    pub fn peer_url(&self, peer: &crate::config::PeerConfig) -> String {
        self.peer_urls
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(&peer.id)
            .cloned()
            .unwrap_or_else(|| peer.url.clone())
    }

    pub fn tier_healthy(&self, name: &str) -> bool {
        self.tiers
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .is_some_and(|r| r.healthy && r.detail["configured_model_listed"] != false)
    }

    /// Whether the peer's last health probe succeeded. A peer that fails
    /// probes is not contacted for listings or forwarded calls: its socket
    /// may accept a connection and still never answer.
    pub fn peer_healthy(&self, id: &str) -> bool {
        self.peers
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .is_some_and(|r| r.healthy)
    }

    pub fn set_tier(&self, name: &str, outcome: Result<Value, String>, latency_ms: u64) {
        let mut tiers = self.tiers.write().unwrap_or_else(|p| p.into_inner());
        let entry = tiers.entry(name.to_owned()).or_default();
        if matches!(outcome, Ok(Value::Null)) {
            // A successful completion (possibly a manual override) must not
            // rewrite what the last model catalog actually advertised.
            if entry.detail["configured_model_listed"] == false {
                entry.healthy = false;
                entry
                    .error
                    .get_or_insert_with(|| "configured model not listed in /models".to_owned());
            } else {
                let catalog = entry.detail.take();
                entry.record(Ok(catalog), latency_ms);
            }
        } else {
            entry.record(outcome, latency_ms);
        }
    }

    /// A successful catalog request is only discovery evidence. A response
    /// listing other models marks this configured route as unavailable.
    pub fn set_tier_probe(&self, name: &str, outcome: Result<Value, String>, latency_ms: u64) {
        let mut tiers = self.tiers.write().unwrap_or_else(|p| p.into_inner());
        let entry = tiers.entry(name.to_owned()).or_default();
        match outcome {
            Ok(detail) if detail["configured_model_listed"] == false => {
                entry.record(
                    Err("configured model not listed in /models".into()),
                    latency_ms,
                );
                // Keep the discovery payload (`configured_model_listed` must
                // stay false) even though the route is now unhealthy.
                entry.detail = detail;
            }
            outcome => entry.record(outcome, latency_ms),
        }
    }

    /// Record one verified completion latency for routing tie-breakers.
    pub(crate) fn record_tier_completion(&self, name: &str, latency_ms: u64) {
        self.tiers
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .entry(name.to_owned())
            .or_default()
            .observe_completion(latency_ms);
    }

    /// Non-blocking provider-capacity snapshot for one account group. Used by
    /// the router before dispatch and by the routing benchmarks.
    pub fn capacity_peek(&self, group: &str) -> CapacityPeek {
        self.provider_capacity
            .peek(group, self.config.routing.provider_capacity.get(group))
    }

    /// Reserve and immediately release one admission. Returns the denial
    /// code when the group is busy, cooling down or out of window quota.
    pub fn capacity_admit(&self, group: &str) -> Option<&'static str> {
        let limits = self.config.routing.provider_capacity.get(group);
        let lease = match self.provider_capacity.acquire(group, limits, None) {
            Ok(lease) => lease,
            Err(denied) => return Some(denied.code()),
        };
        lease.admit().err().map(|denied| denied.code())
    }

    /// Charge a completed request's tokens/spend against rolling windows.
    pub fn capacity_record_usage(&self, group: &str, tokens: u64, cost_usd: f64) {
        self.provider_capacity.record_usage(
            group,
            self.config.routing.provider_capacity.get(group),
            tokens,
            cost_usd,
        );
    }

    /// Hold one admission slot for `action`. Diagnostics and routing
    /// benchmarks use this to observe busy-tier demotion without a network
    /// call. If the group is already unavailable `action` still runs.
    pub fn with_capacity_hold<R>(&self, group: &str, action: impl FnOnce() -> R) -> R {
        let limits = self.config.routing.provider_capacity.get(group);
        let _lease = self.provider_capacity.acquire(group, limits, None).ok();
        action()
    }

    /// Bench a group for `duration` as an upstream 429 would, escalating the
    /// consecutive-failure backoff exactly like the router.
    pub fn capacity_cool_down(&self, group: &str, duration: Duration) {
        let limits = self.config.routing.provider_capacity.get(group);
        if let Ok(lease) = self.provider_capacity.acquire(group, limits, None) {
            lease.cool_down(duration);
        }
    }

    pub fn nas_healthy(&self) -> bool {
        self.nas.read().unwrap_or_else(|p| p.into_inner()).healthy
    }

    /// Minimal unauthenticated document for peers and uptime monitors.
    pub fn health(&self) -> Value {
        let tiers: BTreeMap<String, bool> = read(&self.tiers)
            .into_iter()
            .map(|(k, v)| (k, v.healthy))
            .collect();
        let local_ok = self
            .config
            .tiers
            .iter()
            .filter(|t| t.node_local)
            .any(|t| tiers.get(&t.name).copied().unwrap_or(false));
        json!({
            "service": "kamimusuhi-resident",
            "version": env!("CARGO_PKG_VERSION"),
            "node": self.config.node.id,
            "role": self.config.node.role.as_str(),
            "mode": crate::capabilities::mode(&self.config).as_str(),
            "authoritative_state": self.config.node.role == crate::config::NodeRole::Continuity,
            "capabilities": crate::capabilities::local(&self.config)
                .into_iter().collect::<Vec<_>>(),
            "started_at": iso8601(self.started),
            "uptime_secs": unix_now().saturating_sub(self.started),
            "boot_epoch": self.boot_epoch,
            "tiers": tiers,
            "local_llm": local_ok,
            "nas": self.nas_healthy(),
            "kcore": read(&self.kcore).get("state").cloned().unwrap_or(Value::Null),
            "gpu": read(&self.gpu).map(|g| g.detail),
            "dialogue_hosts": self.dialogue_hosts.host_count(),
            "pending_tasks": self.delegations.pending_count(),
            "identity_declaration": crate::identity::declaration(&self.config)
                .unwrap_or_else(|reason| json!({"version":1,"error":reason})),
        })
    }

    /// Spec-shaped light/heavy node state: the minimum the continuity node
    /// must hold to remain *the* runtime while heavy nodes come and go.
    /// `active_goal` and `active_session` are references (ids/titles), not
    /// bodies — memory stays in the canonical store this node guards.
    pub fn node_state(&self) -> Value {
        let mode = crate::capabilities::mode(&self.config);
        let peers: BTreeMap<String, ProbeResult> = read(&self.peers);
        let heavy_available = match mode {
            kamimusuhi_node::NodeMode::Light => peers.values().any(|p| p.healthy),
            kamimusuhi_node::NodeMode::Heavy => true,
        };
        let last_probe = read(&self.tiers)
            .values()
            .chain(peers.values())
            .map(|p| p.checked_at)
            .chain(std::iter::once(read(&self.nas).checked_at))
            .max()
            .unwrap_or(0);
        let last_error = read(&self.tiers)
            .values()
            .chain(peers.values())
            .chain(std::iter::once(&read(&self.nas)))
            .filter_map(|p| p.error.clone().map(|e| (p.checked_at, e)))
            .max_by_key(|(at, _)| *at)
            .map(|(_, e)| e);
        let active_goal = self
            .commitments
            .list(false)
            .first()
            .map(|c| json!({"id": c.id, "goal": c.goal}));
        let sessions: Vec<String> = {
            let turns = self.turns.lock().unwrap_or_else(|p| p.into_inner());
            turns.keys().cloned().collect()
        };
        let pending = self.delegations.pending_count();
        let running = self.delegations.in_flight_count();
        json!({
            "node_id": self.config.node.id,
            "mode": mode.as_str(),
            "status": if running > 0 || !sessions.is_empty() { "busy" } else { "idle" },
            "active_sessions": sessions,
            "active_goal": active_goal,
            "heavy_node_available": heavy_available,
            "pending_tasks": pending,
            "last_heartbeat": (last_probe > 0).then(|| iso8601(last_probe)),
            "last_error": last_error,
        })
    }

    /// Full status for `kamimusuhi status`.
    pub fn status(&self) -> Value {
        let (spool_bytes, spool_files) = self.spool.backlog();
        let sync = read(&self.sync);
        let nas = read(&self.nas);
        let tiers: BTreeMap<String, Value> = read(&self.tiers)
            .into_iter()
            .map(|(k, v)| (k, v.view()))
            .collect();
        let peers: BTreeMap<String, Value> = read(&self.peers)
            .into_iter()
            .map(|(k, v)| (k, v.view()))
            .collect();
        let order: Vec<&str> = self.config.tiers.iter().map(|t| t.name.as_str()).collect();
        let live = self.route_health.lock().unwrap_or_else(|p| p.into_inner());
        let completions: BTreeMap<_, _> = self
            .config
            .tiers
            .iter()
            .map(|tier| {
                let sample = live.get(&tier.name);
                let status = match sample {
                    Some(sample) if sample.last_failure_at.is_some() => "failed",
                    Some(sample) if sample.last_observed_at.is_some() => "answered",
                    _ => "unmeasured",
                };
                let quality: BTreeMap<_, _> = kamimusuhi_runtime::route_gate::RouteLane::CHAT_LANES
                    .into_iter()
                    .filter_map(|lane| {
                        let record = sample?.lane_record(lane);
                        let bps = record.quality_bps()?;
                        Some((
                            crate::router::lane_name(lane),
                            json!({
                                "quality_bps": bps, "quality_samples": record.quality_samples
                            }),
                        ))
                    })
                    .collect();
                (
                    tier.name.as_str(),
                    json!({
                        "generation_quality": quality,
                        "status": status,
                        "observations": sample.map_or(0, |sample| sample.window_requests),
                        "failures": sample.map_or(0, |sample| sample.window_failures),
                    }),
                )
            })
            .collect();
        drop(live);
        let active = self
            .config
            .tiers
            .iter()
            .find(|t| {
                t.condition == crate::config::TierCondition::Always && self.tier_healthy(&t.name)
            })
            .map(|t| t.name.clone());
        let cost_guard = self.cost_guard.lock().unwrap_or_else(|p| p.into_inner());
        let cost_status = json!({
            "session_usd": cost_guard.spent_usd(),
            "daily_usd": cost_guard.day_spent_usd(),
            "monthly_usd": cost_guard.month_spent_usd(),
            "session_remaining_usd": cost_guard.remaining_usd(),
            "unpriced_requests": cost_guard.unpriced_requests(),
        });
        drop(cost_guard);
        let mut doc = json!({
            "node": self.health(),
            "node_state": self.node_state(),
            "services": {
                "dialogue": self.config.dialogue.is_some(),
                "agents": self.task_plane.is_some() || !self.config.peers.is_empty(),
            },
            "delegations": self.delegations.status(),
            "process": crate::selfmon::read(),
            "peers": peers,
            "routing": {
                "order": order,
                "active_primary": active,
                "tiers": tiers,
                "completions": completions,
                "provider_capacity": self.provider_capacity.status(),
                "last_route": read(&self.last_route),
                "usage": self.usage.snapshot(),
                "cost_guard": cost_status,
                "requests": self.requests.load(Ordering::Relaxed),
            },
            "nas": {
                "configured": self.config.nas.is_some(),
                "root": self.config.nas.as_ref().map(|n| n.root.display().to_string()),
                "probe": nas.view(),
                "spool_backlog_bytes": spool_bytes,
                "spool_backlog_files": spool_files,
                "spool_warn": spool_bytes > self.config.paths.spool_warn_bytes,
                "sync": {
                    "last_run": (sync.last_run > 0).then(|| iso8601(sync.last_run)),
                    "last_success": (sync.last_success > 0).then(|| iso8601(sync.last_success)),
                    "in_progress_since": (sync.in_progress_since > 0).then(|| iso8601(sync.in_progress_since)),
                    "last": sync.last,
                    "total_delivered_files": sync.total_delivered_files,
                },
            },
            "hai_account": read(&self.account).map(|a| a.view()),
            "kcore": read(&self.kcore),
            "cognition": read(&self.cognition),
            "memory_stall": read(&self.memory_stall),
            "snapshot": read(&self.snapshot),
            "mcp": self.mcp.iter().map(|m| m.status()).collect::<Vec<_>>(),
            "jobs": read(&*self.jobs),
            "task_plane": self.task_plane.as_ref().map(|p| p.status()),
            "commitments": self.commitments.summary(),
            "intercom": self.intercom.summary(),
            "social": self.social.summary(),
            "approvals_pending": self.approvals.list(true).iter().map(|a| a.view()).collect::<Vec<_>>(),
            "generated_at": iso8601(unix_now()),
        });
        crate::status::attach_interoception(&mut doc);
        doc
    }
}

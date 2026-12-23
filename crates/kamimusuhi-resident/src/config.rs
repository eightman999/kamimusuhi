//! Resident node configuration.
//!
//! The file holds topology and policy only. Credentials are never stored in
//! it: every secret is referenced by the *name* of an environment variable,
//! which systemd loads from a mode-600 file outside the repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG_PATH: &str = "/srv/kamimusuhi/config/resident.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    /// 24h node: continuity, scheduler, authoritative state (Raspberry Pi).
    Continuity,
    /// Daytime node: cognition, reflection, GPU jobs (llm_master).
    Cognition,
}

impl NodeRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continuity => "continuity",
            Self::Cognition => "cognition",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub node: NodeConfig,
    pub paths: PathsConfig,
    #[serde(default)]
    pub nas: Option<NasConfig>,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
    #[serde(default)]
    pub tiers: Vec<TierConfig>,
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub hai_account: Option<HaiAccountConfig>,
    #[serde(default)]
    pub kcore: Option<KCoreConfig>,
    #[serde(default)]
    pub snapshot: Option<SnapshotConfig>,
    #[serde(default)]
    pub dialogue: Option<DialogueConfig>,
    /// Poll explicitly selected subjects for bounded idle cognition. The
    /// runtime's c0.idle policy owns eligibility, persistence and API budgets.
    #[serde(default)]
    pub cognition: Option<CognitionConfig>,
    /// Read-only check that canonical memory keeps growing while
    /// conversation accumulates (see memory_stall.rs). On by default on a
    /// node with `dialogue`; it only observes and reports.
    #[serde(default)]
    pub memory_stall: MemoryStallConfig,
    #[serde(default)]
    pub libraries: Vec<LibraryConfig>,
    /// MCP servers this node runs (stdio). Their tools join `/v1/tools`.
    #[serde(default)]
    pub mcp_servers: Vec<crate::mcp::McpServerConfig>,
    /// Commands run periodically on this node (e.g. mirror `git pull`).
    #[serde(default)]
    pub jobs: Vec<crate::jobs::JobConfig>,
    #[serde(default)]
    pub intervals: Intervals,
    /// External agent harnesses this node runs tasks on (task plane).
    #[serde(default)]
    pub task_plane: Option<TaskPlaneConfig>,
    /// The commitment engine: durable goals pursued across turns and
    /// restarts (see commitments.rs).
    #[serde(default)]
    pub commitments: CommitmentsConfig,
    /// Sister-to-sister messaging: envelopes between the individuals on
    /// different nodes, delivered as dialogue turns (see intercom.rs).
    #[serde(default)]
    pub intercom: IntercomConfig,
    /// Model adjudication for tools listed in an MCP server's
    /// `judge_required` (see judge.rs).
    #[serde(default)]
    pub tool_judge: ToolJudgeConfig,
    /// Bounds on the built-in `http_request` tool: which hosts and methods
    /// it may use. Both are allowlists that fail closed — an empty host
    /// list (the default) refuses every request (see tools.rs).
    #[serde(default)]
    pub tools: ToolsConfig,
    /// Code self-improvement policy; absent disables autonomous application.
    #[serde(default)]
    pub self_improvement: Option<SelfImprovementConfig>,
    /// Typed node-task delegation (`POST /task`): queueing, retries and
    /// deadlines for work this node hands to a peer — and for work peers
    /// hand to this node (see delegation.rs).
    #[serde(default)]
    pub delegation: DelegationConfig,
    /// Social embodiment policy & initiative engine for external surfaces (Discord).
    #[serde(default)]
    pub social: Option<SocialConfig>,
    /// Personal newspaper feed configuration (e.g. optional NAS Muse backup paths).
    #[serde(default)]
    pub feed: FeedConfig,
}

/// Configuration for Mio's personal newspaper feed and external context sources.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedConfig {
    /// No timer or automatic generation on a brief edit. Explicit requests
    /// remain available. Older configurations keep their scheduled feed.
    #[serde(default)]
    pub manual_only: bool,
    /// Avoid even looking for local mounts or asking peers for backups.
    #[serde(default)]
    pub disable_muse_backup: bool,
    /// Optional paths to Muse memory backups on NAS or local disk. Each entry
    /// may point to a `.tar.gz` archive, a directory containing `latest.tar.gz`,
    /// or an extracted backup directory (`MEMORY.md` / `USER.md` / `memory/`).
    /// When empty, standard NAS mount locations are auto-discovered.
    #[serde(default)]
    pub muse_backup_paths: Vec<PathBuf>,
}

/// Social embodiment policy, retention bounds, and initiative settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocialConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Allow authorized users to invoke reactive turns via Discord User-Installable
    /// App commands from arbitrary guilds, DMs, or group DMs. Proactive initiative
    /// messages remain strictly restricted to configured guild initiative channels.
    #[serde(default = "default_true")]
    pub allow_user_app: bool,
    #[serde(default)]
    pub guild_id: Option<u64>,
    #[serde(default)]
    pub allowed_channel_ids: Vec<u64>,
    #[serde(default)]
    pub public_channel_ids: Vec<u64>,
    #[serde(default)]
    pub initiative_channel_ids: Vec<u64>,
    #[serde(default)]
    pub allowed_user_ids: Vec<u64>,
    #[serde(default)]
    pub operator_user_id: Option<u64>,
    #[serde(default = "default_social_operator_subject")]
    pub operator_subject: String,
    #[serde(default = "default_reactive_min_interval_secs")]
    pub reactive_min_interval_secs: u64,
    #[serde(default = "default_reactive_max_per_hour")]
    pub reactive_max_per_hour: u64,
    #[serde(default = "default_initiative_min_interval_secs")]
    pub initiative_min_interval_secs: u64,
    #[serde(default = "default_initiative_max_per_day")]
    pub initiative_max_per_day: u64,
    #[serde(default = "default_social_poll_secs")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_user_utterance_ttl_secs")]
    pub user_utterance_ttl_secs: u64,
    #[serde(default = "default_max_user_utterances_per_channel")]
    pub max_user_utterances_per_channel: usize,
    #[serde(default)]
    pub findings_path: Option<PathBuf>,
}

fn default_social_operator_subject() -> String {
    "operator".to_owned()
}
const fn default_reactive_min_interval_secs() -> u64 {
    1
}
const fn default_reactive_max_per_hour() -> u64 {
    60
}
const fn default_initiative_min_interval_secs() -> u64 {
    600
}
const fn default_initiative_max_per_day() -> u64 {
    8
}
const fn default_social_poll_secs() -> u64 {
    60
}
const fn default_user_utterance_ttl_secs() -> u64 {
    7 * 24 * 3600
}
const fn default_max_user_utterances_per_channel() -> usize {
    64
}

impl Default for SocialConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_user_app: true,
            guild_id: None,
            allowed_channel_ids: Vec::new(),
            public_channel_ids: Vec::new(),
            initiative_channel_ids: Vec::new(),
            allowed_user_ids: Vec::new(),
            operator_user_id: None,
            operator_subject: default_social_operator_subject(),
            reactive_min_interval_secs: default_reactive_min_interval_secs(),
            reactive_max_per_hour: default_reactive_max_per_hour(),
            initiative_min_interval_secs: default_initiative_min_interval_secs(),
            initiative_max_per_day: default_initiative_max_per_day(),
            poll_interval_secs: default_social_poll_secs(),
            user_utterance_ttl_secs: default_user_utterance_ttl_secs(),
            max_user_utterances_per_channel: default_max_user_utterances_per_channel(),
            findings_path: None,
        }
    }
}

impl SocialConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.guild_id == Some(0)
            || self.operator_user_id == Some(0)
            || self.allowed_channel_ids.contains(&0)
            || self.public_channel_ids.contains(&0)
            || self.initiative_channel_ids.contains(&0)
            || self.allowed_user_ids.contains(&0)
        {
            return Err("social Discord IDs must be positive integers".to_owned());
        }
        if !self.allowed_channel_ids.is_empty()
            && (self
                .public_channel_ids
                .iter()
                .any(|id| !self.allowed_channel_ids.contains(id))
                || self
                    .initiative_channel_ids
                    .iter()
                    .any(|id| !self.allowed_channel_ids.contains(id)))
        {
            return Err(
                "social public_channel_ids and initiative_channel_ids must be subsets of allowed_channel_ids"
                    .to_owned(),
            );
        }
        if !crate::dialogue::valid_subject(&self.operator_subject) {
            return Err("social.operator_subject is not a valid dialogue subject".to_owned());
        }
        if self.reactive_max_per_hour == 0
            || self.initiative_max_per_day == 0
            || self.poll_interval_secs == 0
            || self.user_utterance_ttl_secs == 0
            || self.max_user_utterances_per_channel == 0
        {
            return Err("social rate/retention/poll limits must be positive".to_owned());
        }
        if self
            .findings_path
            .as_ref()
            .is_some_and(|p| !p.is_absolute())
        {
            return Err("social.findings_path must be absolute".to_owned());
        }
        Ok(())
    }
}

/// Subjects to poll while no foreground turn is running. Absence of this
/// block disables the scheduler; subjects are never inferred from history.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionConfig {
    pub subjects: Vec<String>,
    #[serde(default = "default_cognition_poll")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_cognition_timeout")]
    pub timeout_secs: u64,
}

const fn default_cognition_poll() -> u64 {
    30
}

const fn default_cognition_timeout() -> u64 {
    180
}

impl CognitionConfig {
    pub fn validate(&self) -> Result<(), String> {
        let unique: std::collections::BTreeSet<_> = self.subjects.iter().collect();
        if self.subjects.is_empty()
            || self.subjects.len() > 32
            || unique.len() != self.subjects.len()
            || self
                .subjects
                .iter()
                .any(|subject| !crate::dialogue::valid_subject(subject))
        {
            return Err("cognition.subjects must contain 1-32 unique dialogue subjects".to_owned());
        }
        if !(1..=3600).contains(&self.poll_interval_secs) || !(1..=600).contains(&self.timeout_secs)
        {
            return Err("cognition poll/timeout limits are invalid".to_owned());
        }
        Ok(())
    }
}

/// Memory stall check: how often the resident asks the runtime for the
/// read-only `memory-stall` signal, and the thresholds it passes. Both
/// thresholds must be reached before `/status` reports a stall; the
/// defaults (40 user utterances *and* 48 hours since memory last grew) are
/// chosen to rarely fire on a healthy individual.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryStallConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_memory_stall_interval")]
    pub check_interval_secs: u64,
    #[serde(default = "default_memory_stall_utterances")]
    pub min_user_utterances: u64,
    #[serde(default = "default_memory_stall_quiet")]
    pub min_quiet_secs: u64,
    #[serde(default = "default_memory_stall_timeout")]
    pub timeout_secs: u64,
}

const fn default_memory_stall_interval() -> u64 {
    900
}

const fn default_memory_stall_utterances() -> u64 {
    kamimusuhi_runtime::memory_stall::DEFAULT_MIN_USER_UTTERANCES
}

const fn default_memory_stall_quiet() -> u64 {
    kamimusuhi_runtime::memory_stall::DEFAULT_MIN_QUIET_SECS
}

const fn default_memory_stall_timeout() -> u64 {
    45
}

impl Default for MemoryStallConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            check_interval_secs: default_memory_stall_interval(),
            min_user_utterances: default_memory_stall_utterances(),
            min_quiet_secs: default_memory_stall_quiet(),
            timeout_secs: default_memory_stall_timeout(),
        }
    }
}

impl MemoryStallConfig {
    pub fn thresholds(&self) -> kamimusuhi_runtime::memory_stall::MemoryStallThresholds {
        kamimusuhi_runtime::memory_stall::MemoryStallThresholds {
            min_user_utterances: self.min_user_utterances,
            min_quiet_secs: self.min_quiet_secs,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.thresholds()
            .validate()
            .map_err(|e| format!("memory_stall: {e}"))?;
        if !(60..=86_400).contains(&self.check_interval_secs)
            || !(1..=600).contains(&self.timeout_secs)
        {
            return Err(
                "memory_stall: check_interval_secs must be 60-86400 and timeout_secs 1-600"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// Delegation lifecycle bounds. Defaults are sized for a light node on a
/// Raspberry Pi: a couple of workers, generous retries, tight queue caps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Worker threads running tasks (inbound and outbound share the pool).
    /// Local LLM calls block the worker for the call's duration; keep this
    /// small on the Pi so delegated work never saturates the CPU.
    #[serde(default = "default_delegation_workers")]
    pub workers: usize,
    /// Submit attempts before a delegation fails permanently.
    #[serde(default = "default_delegation_attempts")]
    pub max_attempts: u32,
    /// Backoff between submit attempts, seconds.
    #[serde(default = "default_delegation_retry_secs")]
    pub retry_secs: u64,
    /// Poll interval while a task runs remotely, milliseconds.
    #[serde(default = "default_delegation_poll_ms")]
    pub poll_ms: u64,
    /// Consecutive poll transport failures before the task goes back to
    /// `retry_pending` (the peer may have restarted and still hold the
    /// record — the idempotent re-submit reconciles).
    #[serde(default = "default_poll_error_limit")]
    pub poll_error_limit: u32,
    /// Deadline applied when a submission sets none, milliseconds.
    #[serde(default = "default_task_timeout_ms")]
    pub default_timeout_ms: u64,
    /// Cap on a submission's `timeout_ms`.
    #[serde(default = "default_task_max_timeout_ms")]
    pub max_timeout_ms: u64,
    /// Open outbound delegations allowed before new submissions are
    /// refused with `queue_full`.
    #[serde(default = "default_delegation_queue")]
    pub max_queue: usize,
    /// Connect+read bound for submit/poll calls to peers, seconds.
    #[serde(default = "default_delegation_http_timeout")]
    pub http_timeout_secs: u64,
}

const fn default_delegation_workers() -> usize {
    2
}

const fn default_delegation_attempts() -> u32 {
    6
}

const fn default_delegation_retry_secs() -> u64 {
    15
}

const fn default_delegation_poll_ms() -> u64 {
    1500
}

const fn default_poll_error_limit() -> u32 {
    3
}

const fn default_task_timeout_ms() -> u64 {
    120_000
}

const fn default_task_max_timeout_ms() -> u64 {
    900_000
}

const fn default_delegation_queue() -> usize {
    256
}

const fn default_delegation_http_timeout() -> u64 {
    10
}

impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            workers: default_delegation_workers(),
            max_attempts: default_delegation_attempts(),
            retry_secs: default_delegation_retry_secs(),
            poll_ms: default_delegation_poll_ms(),
            poll_error_limit: default_poll_error_limit(),
            default_timeout_ms: default_task_timeout_ms(),
            max_timeout_ms: default_task_max_timeout_ms(),
            max_queue: default_delegation_queue(),
            http_timeout_secs: default_delegation_http_timeout(),
        }
    }
}

/// Which model screens `judge_required` tool calls before they run, and
/// what happens when it cannot answer. The default asks the `hai` tier
/// and queues the call for the operator when no verdict comes back, so an
/// absent judge is a human question, never a silent yes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolJudgeConfig {
    /// Judge in router model syntax: a tier name (`hai`), `tier/model`,
    /// or `kamimusuhi` to let the router pick.
    #[serde(default = "default_judge_model")]
    pub model: String,
    /// Fallback when the judge is unreachable or answers unusably.
    #[serde(default)]
    pub on_unavailable: JudgeUnavailable,
    /// Extra operator policy appended to the judge's instructions.
    #[serde(default)]
    pub policy: Option<String>,
}

fn default_judge_model() -> String {
    "hai".to_owned()
}

impl Default for ToolJudgeConfig {
    fn default() -> Self {
        Self {
            model: default_judge_model(),
            on_unavailable: JudgeUnavailable::default(),
            policy: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeUnavailable {
    /// Queue the call for the human operator (the `approval_required` path).
    #[default]
    Approval,
    /// Refuse the call outright.
    Deny,
}

/// Policy for the built-in `http_request` tool. Everything not listed here
/// is refused: the default (no hosts) disables the tool entirely.
/// Access boundary for self-inspection of this node's own runtime state,
/// configuration, logs and individual directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    /// Only explicitly registered libraries, repositories and MCP servers.
    #[default]
    Standard,
    /// Also exposes read-only `self_inspect` over this node's own root,
    /// config, individual directory, current_state, logs and mounted NAS,
    /// while still refusing secret/credential files and paths outside those
    /// roots.
    Full,
}

impl AccessMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsConfig {
    /// Hostnames `http_request` may contact. An entry matches the request
    /// host exactly or as a parent domain (`github.com` admits
    /// `api.github.com`). Exact hostnames only: no schemes, ports, paths
    /// or wildcards — and no suffix that is itself public-suffix shaped
    /// belongs here. Empty (the default) refuses every request.
    #[serde(default)]
    pub http_allow_hosts: Vec<String>,
    /// Uppercase methods `http_request` may use. The default is GET and
    /// POST; PUT/PATCH/DELETE are opt-in.
    #[serde(default = "default_http_allow_methods")]
    pub http_allow_methods: Vec<String>,
    /// Existing private AgentHub worker credential; no new token is issued.
    #[serde(default)]
    pub agenthub_token_file: Option<PathBuf>,
    /// Named Git roots exposed to the individual. Empty disables Git access.
    #[serde(default)]
    pub git_repositories: Vec<crate::git_tool::RepositoryConfig>,
    /// Explicit service-manager targets exposed to the individual.
    #[serde(default)]
    pub services: Vec<crate::service_control::ServiceConfig>,
    /// Self-inspection access mode (`standard` or `full`).
    #[serde(default)]
    pub access_mode: AccessMode,
    /// Optional local RustXNG HTTP API base URL (e.g. `http://127.0.0.1:29483`).
    /// When set, exposes the native `rustxng` tool (`/search`, `/scrape`,
    /// `/extract`, `/map`, `/crawl`, `/research`, `/healthz`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustxng_url: Option<String>,
    /// Optional `MaryCache/imozuru` skill directory (`SKILL.md` + `scripts/`).
    /// When set, exposes the native `imozuru` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imozuru_dir: Option<PathBuf>,
    /// Optional directory where `imozuru` topics (`<topic>/sources/`, `map.md`,
    /// `watch.tsv`) are stored. Defaults to `$HOME/research`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research_dir: Option<PathBuf>,
    /// Substrings that always put a `host_exec` command behind operator
    /// approval, even when `access_mode` is `full` and the allow patterns
    /// matched. Checked as plain substring matches against the raw
    /// command line (e.g. `"curl"`, `"sudo "`, `"| sh"`).
    #[serde(default)]
    pub host_exec_deny_patterns: Vec<String>,
    /// Substrings that let a `host_exec` command run immediately without
    /// approval (e.g. `"cargo "`, `"uptime"`, `"df "`). A command matching
    /// none of them falls back to `host_exec_require_approval`.
    #[serde(default)]
    pub host_exec_allow_patterns: Vec<String>,
    /// When true (the default), a `host_exec` command that matches no
    /// `host_exec_allow_patterns` — or any `host_exec_deny_patterns` — is
    /// queued for operator approval (`POST /v1/approvals/decide`) instead
    /// of running. `bash -c` gives the model full shell syntax, so the
    /// default closes the path from prompt injection to arbitrary host
    /// code execution.
    #[serde(default = "default_true")]
    pub host_exec_require_approval: bool,
}

fn default_http_allow_methods() -> Vec<String> {
    vec!["GET".to_owned(), "POST".to_owned()]
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            http_allow_hosts: Vec::new(),
            http_allow_methods: default_http_allow_methods(),
            agenthub_token_file: None,
            git_repositories: Vec::new(),
            services: Vec::new(),
            access_mode: AccessMode::Standard,
            rustxng_url: None,
            imozuru_dir: None,
            research_dir: None,
            host_exec_deny_patterns: Vec::new(),
            host_exec_allow_patterns: Vec::new(),
            host_exec_require_approval: true,
        }
    }
}

/// Commands are operator configuration, never model-supplied shell text.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelfImprovementConfig {
    pub workspace: String,
    /// Test commands as argv arrays (no shell expansion).
    pub tests: Vec<Vec<String>>,
    /// Independent evaluation/lint/regression commands, also argv arrays.
    pub evaluation: Vec<Vec<String>>,
    pub timeout_secs: u64,
}

/// Commitment engine policy. The engine needs a task plane to act; with
/// none configured, commitments still persist but no attempt dispatches.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitmentsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Seconds between engine passes over the commitment list.
    #[serde(default = "default_tick_secs")]
    pub tick_secs: u64,
    /// Commitment attempts in flight at once, over all commitments.
    #[serde(default = "default_max_active")]
    pub max_active: usize,
    /// Identical failure signatures tolerated before climbing the replan
    /// ladder (L0→L1→…).
    #[serde(default = "default_same_failure_limit")]
    pub same_failure_limit: u64,
    /// A running attempt silent this long gets a stall note.
    #[serde(default = "default_stall_note_secs")]
    pub stall_note_secs: u64,
    /// How long an externally-blocked commitment sleeps before retrying.
    #[serde(default = "default_blocked_sleep_secs")]
    pub blocked_sleep_secs: u64,
    /// Per-commitment default attempt budget (unset budgets inherit this).
    #[serde(default = "default_attempt_budget")]
    pub default_attempts: u64,
    /// Per-commitment default wall-clock budget; `null` = no time limit.
    #[serde(default = "default_time_budget")]
    pub default_time_secs: Option<u64>,
    /// Per-commitment default cost budget; `null` = no cost limit.
    #[serde(default)]
    pub default_usd: Option<f64>,
    /// When set (and `dialogue` is configured), commitment outcomes are
    /// delivered to the individual as dialogue turns on this subject:
    /// done, abandoned and each entry into `escalated` become turns she
    /// can remember — the engine's results reach her memory through the
    /// normal intake, not around it. Unset = no delivery.
    #[serde(default)]
    pub notify_subject: Option<String>,
}

const fn default_tick_secs() -> u64 {
    30
}
const fn default_max_active() -> usize {
    2
}
const fn default_same_failure_limit() -> u64 {
    2
}
const fn default_stall_note_secs() -> u64 {
    600
}
const fn default_blocked_sleep_secs() -> u64 {
    900
}
const fn default_attempt_budget() -> u64 {
    30
}
const fn default_time_budget() -> Option<u64> {
    Some(6 * 3600)
}

impl Default for CommitmentsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_secs: default_tick_secs(),
            max_active: default_max_active(),
            same_failure_limit: default_same_failure_limit(),
            stall_note_secs: default_stall_note_secs(),
            blocked_sleep_secs: default_blocked_sleep_secs(),
            default_attempts: default_attempt_budget(),
            default_time_secs: default_time_budget(),
            default_usd: None,
            notify_subject: None,
        }
    }
}

/// Sister-to-sister messaging between the individuals hosted on peer
/// nodes. Each node that hosts an individual (`dialogue` configured)
/// accepts envelopes over `POST /v1/intercom` and turns them into dialogue
/// turns under the subject `sister-<from>`. Replies are active — the
/// individual calls `peer_say` — except in conversations the operator
/// opened with an auto-reply budget, where each turn's response is
/// forwarded until the budget or the hop limit runs out.
///
/// Delivery is direct HTTP first; when the peer is unreachable and a
/// `relay` is configured, the envelope goes through the relay's per-node
/// mailbox and the receiver's poller picks it up. Both paths converge on
/// the same deduplicated accept path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntercomConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Total forwards a conversation tolerates before envelopes drop —
    /// the hard ceiling on unattended back-and-forth.
    #[serde(default = "default_max_hops")]
    pub max_hops: u64,
    /// Per-attempt delivery timeout.
    #[serde(default = "default_intercom_timeout")]
    pub send_timeout_secs: u64,
    /// Base backoff between delivery attempts (doubles to a 1h cap).
    #[serde(default = "default_intercom_retry")]
    pub retry_secs: u64,
    /// Delivery attempts before a message is dead-lettered.
    #[serde(default = "default_intercom_attempts")]
    pub max_attempts: u32,
    /// Outbound messages accepted per peer per UTC day.
    #[serde(default = "default_daily_limit")]
    pub per_peer_daily_limit: u64,
    /// Auto-reply turns granted when the operator opens a conversation —
    /// and the ceiling on budgets arriving inside inbound envelopes.
    #[serde(default = "default_auto_turns")]
    pub auto_reply_turns: u64,
    /// Relay mailbox for peers unreachable directly, and this node's own
    /// inbound path when it cannot be reached (see deploy/relay).
    #[serde(default)]
    pub relay: Option<RelayConfig>,
    /// Display metadata for the sister individuals, keyed by peer id —
    /// the name the individual sees in incoming messages.
    #[serde(default)]
    pub sisters: BTreeMap<String, SisterConfig>,
}

/// A mailbox relay, e.g. the Cloudflare Worker in `deploy/relay`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayConfig {
    /// Base URL, e.g. `https://kamimusuhi-relay.<account>.workers.dev`.
    pub url: String,
    /// Environment variable holding the relay bearer token.
    #[serde(default = "default_relay_token_env")]
    pub token_env: String,
    /// Seconds between inbox polls.
    #[serde(default = "default_relay_poll")]
    pub poll_secs: u64,
}

/// How a sister individual is presented in message framing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SisterConfig {
    /// e.g. `長女` — shown to the receiving individual.
    pub label: String,
    /// Optional context line (who she is, what her node does).
    #[serde(default)]
    pub note: Option<String>,
}

const fn default_max_hops() -> u64 {
    12
}
const fn default_intercom_timeout() -> u64 {
    30
}
const fn default_intercom_retry() -> u64 {
    60
}
const fn default_intercom_attempts() -> u32 {
    72
}
const fn default_daily_limit() -> u64 {
    200
}
const fn default_auto_turns() -> u64 {
    6
}
fn default_relay_token_env() -> String {
    "KAMIMUSUHI_RELAY_TOKEN".to_owned()
}
const fn default_relay_poll() -> u64 {
    15
}

impl Default for IntercomConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_hops: default_max_hops(),
            send_timeout_secs: default_intercom_timeout(),
            retry_secs: default_intercom_retry(),
            max_attempts: default_intercom_attempts(),
            per_peer_daily_limit: default_daily_limit(),
            auto_reply_turns: default_auto_turns(),
            relay: None,
            sisters: BTreeMap::new(),
        }
    }
}

/// Task plane: agent harnesses (Devin, OpenCode, Command Code, …) the
/// individual can delegate work to. Harnesses are listed in `executors`
/// and/or in `executors_file`; the file is re-read whenever it changes, so
/// a harness can be added or removed without restarting the resident
/// (which would interrupt running tasks).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPlaneConfig {
    #[serde(default)]
    pub executors: Vec<kamimusuhi_runtime::agent_exec::ExecutorConfig>,
    /// `{"executors": [...]}`, merged after `executors` (same names are an
    /// error).
    #[serde(default)]
    pub executors_file: Option<PathBuf>,
    /// Directories tasks may run in. Delegation names one of these; no
    /// other path is ever handed to a harness.
    pub workspaces: Vec<WorkspaceConfig>,
    /// Tasks running at once on this node, over all executors.
    #[serde(default = "default_task_concurrency")]
    pub max_concurrent: usize,
    /// How often catalog freshness, `executors_file` and helper servers
    /// are checked.
    #[serde(default = "default_catalog_check")]
    pub check_interval_secs: u64,
    /// Limits over every executor together (each executor may also set
    /// its own `quota`).
    #[serde(default)]
    pub quota: Option<kamimusuhi_runtime::agent_exec::Quota>,
    /// How `executor: auto` chooses: `static` rules, `shadow` (static,
    /// with the history-based choice recorded for comparison) or `history`
    /// (measured outcomes once `history_min_samples` exist).
    #[serde(default)]
    pub routing_mode: RoutingMode,
    #[serde(default = "default_min_samples")]
    pub history_min_samples: usize,
    /// Evaluation battery (`task-battery.example.json` format); the
    /// built-in Q1–Q7 battery otherwise.
    #[serde(default)]
    pub battery_file: Option<PathBuf>,
    /// Caps for tasks that spawn sub-tasks (`parent_id`, workflow steps,
    /// continuations). Enforced at admission and audited in
    /// `logs/task-budget`.
    #[serde(default)]
    pub sub_agent_budget: SubAgentBudget,
}

/// Depth, fan-out and cost caps for sub-task spawning.
///
/// A root delegation is depth 0; `task_delegate` with `parent_id` and each
/// workflow step are depth 1. `max_depth` is the deepest allowed task, so
/// the default 3 permits a root, a sub-task and two continuations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubAgentBudget {
    #[serde(default = "default_sub_agent_depth")]
    pub max_depth: u32,
    /// Sub-tasks (excluding the root itself) allowed under one root.
    #[serde(default = "default_sub_agent_children")]
    pub max_children_per_root: u32,
    /// Subtree spend allowed under one root, in USD. `None` = no extra cap
    /// (the normal quota and ledger limits still apply).
    #[serde(default)]
    pub max_usd_per_root: Option<f64>,
}

impl Default for SubAgentBudget {
    fn default() -> Self {
        Self {
            max_depth: default_sub_agent_depth(),
            max_children_per_root: default_sub_agent_children(),
            max_usd_per_root: None,
        }
    }
}

const fn default_sub_agent_depth() -> u32 {
    3
}

const fn default_sub_agent_children() -> u32 {
    16
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RoutingMode {
    Static,
    #[default]
    Shadow,
    History,
}

impl RoutingMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Shadow => "shadow",
            Self::History => "history",
        }
    }
}

const fn default_min_samples() -> usize {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub description: Option<String>,
    /// Permit write tasks. They still never touch this directory: each
    /// runs in its own git worktree and branch, merged only by an
    /// explicit operator `apply`.
    #[serde(default)]
    pub allow_write: bool,
}

const fn default_task_concurrency() -> usize {
    2
}

const fn default_catalog_check() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Stable short id used in NAS paths (`logs/<category>/<id>/…`).
    pub id: String,
    pub role: NodeRole,
    /// e.g. `0.0.0.0:7860`.
    pub listen: String,
    /// Environment variable holding the shared node bearer token. Required
    /// for every non-loopback request except `/health`.
    #[serde(default = "default_token_env")]
    pub token_env: String,
    /// Extra capability ids this node advertises on `/capabilities` and in
    /// `/health` (e.g. `"vision"`, `"embedding"` once an adapter exists).
    /// Capabilities derived from the config merge with these — see
    /// capabilities.rs.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_token_env() -> String {
    "KAMIMUSUHI_NODE_TOKEN".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathsConfig {
    /// Local root holding `runtime/ config/ current_state/ cache/ spool/`.
    pub root: PathBuf,
    /// Warn (status: degraded) once the local spool exceeds this size.
    #[serde(default = "default_spool_warn")]
    pub spool_warn_bytes: u64,
}

const fn default_spool_warn() -> u64 {
    8 * 1024 * 1024 * 1024
}

impl PathsConfig {
    pub fn spool(&self) -> PathBuf {
        self.root.join("spool")
    }
    pub fn current_state(&self) -> PathBuf {
        self.root.join("current_state")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn runtime(&self) -> PathBuf {
        self.root.join("runtime")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NasConfig {
    /// Mounted NAS directory (e.g. `/mnt/kamimusuhi`). Only used while the
    /// marker file below exists, so an unmounted mountpoint on the local SSD
    /// is never mistaken for the NAS.
    pub root: PathBuf,
    #[serde(default = "default_marker")]
    pub marker: String,
    #[serde(default = "default_nas_timeout")]
    pub probe_timeout_secs: u64,
}

fn default_marker() -> String {
    ".kamimusuhi-nas".to_owned()
}

const fn default_nas_timeout() -> u64 {
    8
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerConfig {
    pub id: String,
    pub role: NodeRole,
    /// Base URL of the peer resident, e.g. `http://llm-master.example:7860`.
    pub url: String,
    /// Other addresses of the same peer (e.g. LAN and tailnet). The health
    /// probe tries them in order and requests go to whichever answered.
    #[serde(default)]
    pub alt_urls: Vec<String>,
    /// Static capability declaration for delegation routing. The live
    /// `/health` probe carries the peer's advertised capabilities and
    /// overrides this list once a probe has succeeded; the static list is
    /// the fallback for peers that have never been reached (needed so a
    /// task can queue for a peer that is down rather than be rejected).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Delegation preference among capable peers; higher wins, ties keep
    /// config order.
    #[serde(default = "default_peer_priority")]
    pub priority: u32,
    /// Name of the environment variable holding the *envelope
    /// authentication secret* shared with this peer (env-name reference,
    /// like `NodeConfig::token_env` — the value is never read at config
    /// load). When set, every intercom envelope exchanged with this peer
    /// carries a keyed digest (`Envelope::auth`) computed over the
    /// canonical envelope fields, and `accept` rejects unsigned or
    /// wrongly-signed mail from that peer. This closes the spoofing hole
    /// where any bearer-token holder could inject a letter as another
    /// sister node. Leave unset to keep the legacy trust model (any
    /// authenticated sender may claim any configured peer id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
}

const fn default_peer_priority() -> u32 {
    50
}

impl PeerConfig {
    /// `url` first, then `alt_urls`.
    pub fn urls(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.url.as_str()).chain(self.alt_urls.iter().map(String::as_str))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TierCondition {
    /// Eligible for every request.
    #[default]
    Always,
    /// Only for short requests (K0 / local-class work) or when asked for.
    SmallRequest,
}

/// How a tier is paid for — display and policy metadata, mirroring
/// `BillingClass` in the runtime's route gate. `None` means the plan is
/// undeclared; an undeclared tier's cost is shown as unknown, never as free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierBilling {
    /// Self-hosted or peer node; marginal cost is zero.
    Local,
    /// Flat subscription already paid for (e.g. HAI).
    Subscription,
    /// Provider free tier.
    FreeTier,
    /// Per-token billing.
    Metered,
}

impl TierBilling {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Subscription => "subscription",
            Self::FreeTier => "free_tier",
            Self::Metered => "metered",
        }
    }
}

/// One OpenAI-compatible backend in the routing order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierConfig {
    /// Route name (`local`, `llm_master`, `hai`); also accepted as a model
    /// prefix to force this tier (`hai/glm-5.3`).
    pub name: String,
    /// Base URL ending in `/v1`.
    pub base_url: String,
    /// Model sent to the backend when the client asks for `kamimusuhi`.
    pub model: String,
    /// Operator-reviewed upstream response model names; never learned automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_model_aliases: Vec<String>,
    #[serde(default)]
    pub auth_env: Option<String>,
    #[serde(default = "default_tier_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub condition: TierCondition,
    /// True when the backend runs on this node. A peer asking with
    /// `X-Kamimusuhi-Route: local` is served from these tiers only, so the
    /// caller keeps control of its own fallback.
    #[serde(default)]
    pub node_local: bool,
    /// Ask the backend itself not to fall back (used when the backend is a
    /// peer resident).
    #[serde(default)]
    pub peer_local_only: bool,
    /// Seconds between health probes for this tier.
    #[serde(default = "default_probe_interval")]
    pub probe_interval_secs: u64,
    /// How this tier is billed. Drives the per-turn cost display; when the
    /// prices below are set, metered turns also get an estimate.
    #[serde(default)]
    pub billing: Option<TierBilling>,
    /// USD per million prompt tokens, for metered tiers.
    #[serde(default)]
    pub input_usd_per_mtok: Option<f64>,
    /// USD per million completion tokens, for metered tiers.
    #[serde(default)]
    pub output_usd_per_mtok: Option<f64>,
    /// Explicit privacy declaration. When omitted, only local/subscription
    /// tiers are trusted with persona memory; free/metered tiers fail closed.
    #[serde(default)]
    pub privacy_ok_for_private_memory: Option<bool>,
    /// Provider contractually retains nothing (`kamimusuhi_zdr_required`).
    /// HAI and tiers whose privacy declaration already permits private
    /// memory are treated as ZDR even when this flag is omitted.
    #[serde(default)]
    pub zdr_ok: bool,
    /// Maximum prompt tokens accepted by this tier, when known.
    #[serde(default)]
    pub context_limit_tokens: Option<u64>,
    /// Approximate per-minute token budget used to avoid predictable 429s.
    #[serde(default)]
    pub approx_tpm_limit: Option<u64>,
    /// Optional account shared with other tiers using the same capacity.
    /// The tier name is used when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_group: Option<String>,
    /// Set false when this backend cannot accept tool calls/results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    /// Whether the tier can suppress reasoning for latency-sensitive chat.
    #[serde(default)]
    pub reasoning_suppression: Option<bool>,
    /// Provider-specific request fields added to every upstream call (e.g.
    /// `{"reasoning_effort": "low"}` for gpt-oss). Fields the client already
    /// set, and the routing-owned `model`/`stream`/`messages`, win.
    #[serde(default)]
    pub extra_body: Option<serde_json::Map<String, serde_json::Value>>,
    /// Request fields removed before calling this tier, for providers that
    /// reject fields they do not know (e.g. `chat_template_kwargs`, which
    /// llama.cpp and HAI accept but strict OpenAI-compatible APIs refuse).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strip_fields: Vec<String>,
    /// Lanes this tier leads ahead of the billing order (e.g. a fast cloud
    /// for `FAST_CHAT`). Privacy, health and spend limits still apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefer_lanes: Vec<kamimusuhi_runtime::route_gate::RouteLane>,
    /// Optional per-session routing header name (e.g. `x-opencode-session`
    /// required by OpenCode Go for routing & prompt caching).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_header: Option<String>,
    /// Optional completion-token floor for reasoning models (e.g. OpenCode Go
    /// `deepseek-v4.1-flash`) so thinking tokens do not exhaust a small caller
    /// `max_tokens` before emitting content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_completion_tokens: Option<u32>,
}

impl TierConfig {
    pub(crate) fn capacity_group(&self) -> &str {
        self.capacity_group.as_deref().unwrap_or(&self.name)
    }

    pub fn validate_identity_model_aliases(&self) -> Result<(), String> {
        if self.identity_model_aliases.len() > 16
            || self.identity_model_aliases.iter().any(|alias| {
                alias.is_empty()
                    || alias.len() > 256
                    || alias.chars().any(|c| c.is_whitespace() || c.is_control())
            })
        {
            return Err("IDENTITY_MODEL_ALIASES_INVALID".to_owned());
        }
        Ok(())
    }
}

const fn default_tier_timeout() -> u64 {
    180
}

const fn default_probe_interval() -> u64 {
    20
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapacityConfig {
    #[serde(default)]
    pub max_concurrent: Option<usize>,
    #[serde(default)]
    pub windows: Vec<ProviderRequestWindow>,
    /// Unix epoch seconds at which a prepaid quota (Genspark, annual plans)
    /// expires. Used only as a routing tie-breaker: spend it before it dies.
    #[serde(default)]
    pub prepaid_expires_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRequestWindow {
    pub seconds: u64,
    pub max_requests: u32,
    /// Optional token ceiling for the same rolling window. `None` keeps the
    /// request-count-only behaviour of earlier configs.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Optional USD ceiling for the same rolling window. `None` keeps the
    /// request-count-only behaviour of earlier configs.
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    /// Requests whose messages total at most this many characters are
    /// "small" and may use `small_request` tiers.
    #[serde(default = "default_small_chars")]
    pub small_request_chars: usize,
    /// Record request/response pairs under `conversations/`.
    #[serde(default = "default_true")]
    pub log_conversations: bool,
    /// User-facing latency ceiling for FAST_CHAT. The production resident
    /// uses this as the RouteGate health cutoff; default is the 4s SLA.
    #[serde(default = "default_fast_chat_latency_ceiling_ms")]
    pub fast_chat_latency_ceiling_ms: u64,
    /// Estimated prompt tokens from which an unhinted request is routed on
    /// the MEMORY_HEAVY lane (context-limit aware, no fast-chat ceiling).
    #[serde(default = "default_memory_heavy_prompt_tokens")]
    pub memory_heavy_prompt_tokens: u64,
    /// The last user message counts as everyday quick chat (`FAST_CHAT`)
    /// up to this many characters; longer requests go to `DEEP_REASONING`.
    #[serde(default = "default_fast_chat_max_input_chars")]
    pub fast_chat_max_input_chars: usize,
    /// Require private-memory eligibility for all requests. Only a node
    /// configured with this off may route a request as public.
    #[serde(default = "default_true")]
    pub private_by_default: bool,
    /// End-to-end dispatch budget including any capacity wait. Without an
    /// override, use the longest eligible tier timeout, once per request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Maximum wait for a slot after checking all eligible alternatives.
    #[serde(default = "default_capacity_wait_ms")]
    pub capacity_wait_ms: u64,
    /// Capacity shared by tiers in each account group.
    #[serde(default = "default_provider_capacity")]
    pub provider_capacity: BTreeMap<String, ProviderCapacityConfig>,
    /// Completion-token assumption used for metered pre-flight estimates
    /// when the request does not carry an explicit limit.
    #[serde(default = "default_max_completion_tokens_for_cost")]
    pub max_completion_tokens_for_cost: u32,
    #[serde(default = "default_max_request_cost_usd")]
    pub max_request_cost_usd: f64,
    #[serde(default = "default_max_session_cost_usd")]
    pub max_session_cost_usd: f64,
    #[serde(default = "default_max_daily_cost_usd")]
    pub max_daily_cost_usd: Option<f64>,
    #[serde(default = "default_max_monthly_cost_usd")]
    pub max_monthly_cost_usd: Option<f64>,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            small_request_chars: default_small_chars(),
            log_conversations: true,
            fast_chat_latency_ceiling_ms: default_fast_chat_latency_ceiling_ms(),
            memory_heavy_prompt_tokens: default_memory_heavy_prompt_tokens(),
            fast_chat_max_input_chars: default_fast_chat_max_input_chars(),
            private_by_default: true,
            request_timeout_secs: None,
            capacity_wait_ms: default_capacity_wait_ms(),
            provider_capacity: default_provider_capacity(),
            max_completion_tokens_for_cost: default_max_completion_tokens_for_cost(),
            max_request_cost_usd: default_max_request_cost_usd(),
            max_session_cost_usd: default_max_session_cost_usd(),
            max_daily_cost_usd: default_max_daily_cost_usd(),
            max_monthly_cost_usd: default_max_monthly_cost_usd(),
        }
    }
}

fn default_provider_capacity() -> BTreeMap<String, ProviderCapacityConfig> {
    BTreeMap::from([(
        "hai".to_owned(),
        ProviderCapacityConfig {
            max_concurrent: Some(1),
            windows: Vec::new(),
            prepaid_expires_at: None,
        },
    )])
}

const fn default_capacity_wait_ms() -> u64 {
    2_000
}

const fn default_small_chars() -> usize {
    1200
}

const fn default_fast_chat_latency_ceiling_ms() -> u64 {
    4_000
}

const fn default_fast_chat_max_input_chars() -> usize {
    200
}

const fn default_memory_heavy_prompt_tokens() -> u64 {
    16_000
}

const fn default_max_completion_tokens_for_cost() -> u32 {
    768
}

const fn default_max_request_cost_usd() -> f64 {
    0.02
}

const fn default_max_session_cost_usd() -> f64 {
    0.50
}

fn default_max_daily_cost_usd() -> Option<f64> {
    Some(0.10)
}

fn default_max_monthly_cost_usd() -> Option<f64> {
    Some(2.00)
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HaiAccountConfig {
    /// e.g. `https://hai-api.hcloud.ltd/api`.
    pub base_url: String,
    pub auth_env: String,
    #[serde(default = "default_account_interval")]
    pub interval_secs: u64,
    /// Balance (JPY) under which status reports a warning.
    #[serde(default)]
    pub low_balance_jpy: f64,
}

const fn default_account_interval() -> u64 {
    900
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KCoreConfig {
    /// Path to the `k-core` binary.
    pub binary: PathBuf,
    /// Initialized runtime directory (canonical `kamimusuhi.sqlite`). The
    /// resident never initializes an individual; see deploy/README.md.
    pub dir: PathBuf,
    #[serde(default = "default_kcore_interval")]
    pub interval_ms: u64,
}

const fn default_kcore_interval() -> u64 {
    60_000
}

/// A read-only reference library held on this node (see `library.rs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryConfig {
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub description: Option<String>,
    /// Upstream origin, for provenance (e.g. a git URL).
    #[serde(default)]
    pub source: Option<String>,
}

/// Dialogue with the individual itself (Persona Core + memory), served by
/// reusing subject-scoped `kamimusuhi-runtime chat --quiet` processes.
/// Only the continuity node, which owns that directory, enables this.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogueConfig {
    /// Path to the `kamimusuhi-runtime` binary.
    pub runtime_binary: PathBuf,
    /// Initialized runtime directory (same individual K-CORE resumes).
    pub dir: PathBuf,
    /// `--privacy` for each turn. `unconstrained` is required while the
    /// persona endpoint may route to HAI.
    #[serde(default = "default_privacy")]
    pub privacy: String,
    #[serde(default = "default_dialogue_timeout")]
    pub timeout_secs: u64,
    /// Turns that may run at once across all clients. Turns for the same
    /// subject still run one at a time, in arrival order.
    #[serde(default = "default_dialogue_concurrency")]
    pub max_concurrent: usize,
    /// How long a subject's persistent dialogue host (`chat --quiet`
    /// child) stays alive without a turn before it is reaped.
    #[serde(default = "default_session_idle_secs")]
    pub session_idle_secs: u64,
    /// Dialogue hosts kept warm at once, across all subjects; a new
    /// subject evicts the least recently used host.
    #[serde(default = "default_host_max")]
    pub host_max: usize,
}

const fn default_session_idle_secs() -> u64 {
    1800
}

const fn default_host_max() -> usize {
    8
}

const fn default_dialogue_concurrency() -> usize {
    2
}

fn default_privacy() -> String {
    "unconstrained".to_owned()
}

const fn default_dialogue_timeout() -> u64 {
    600
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotConfig {
    /// SQLite database to snapshot with `VACUUM INTO`.
    pub database: PathBuf,
    #[serde(default = "default_snapshot_interval")]
    pub interval_secs: u64,
    /// Snapshots kept in the local spool while the NAS is unreachable.
    #[serde(default = "default_spool_keep")]
    pub spool_keep: usize,
}

const fn default_snapshot_interval() -> u64 {
    3600
}

const fn default_spool_keep() -> usize {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intervals {
    #[serde(default = "default_heartbeat")]
    pub heartbeat_secs: u64,
    #[serde(default = "default_sync")]
    pub sync_secs: u64,
    #[serde(default = "default_peer")]
    pub peer_secs: u64,
    #[serde(default = "default_nas_probe")]
    pub nas_probe_secs: u64,
    #[serde(default = "default_gpu")]
    pub gpu_secs: u64,
}

impl Default for Intervals {
    fn default() -> Self {
        Self {
            heartbeat_secs: default_heartbeat(),
            sync_secs: default_sync(),
            peer_secs: default_peer(),
            nas_probe_secs: default_nas_probe(),
            gpu_secs: default_gpu(),
        }
    }
}

const fn default_heartbeat() -> u64 {
    60
}
const fn default_sync() -> u64 {
    30
}
const fn default_peer() -> u64 {
    15
}
const fn default_nas_probe() -> u64 {
    30
}
const fn default_gpu() -> u64 {
    60
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        let id_ok = |id: &str| {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        if !id_ok(&self.node.id) {
            return Err("node.id must be 1-64 chars of [A-Za-z0-9_-]".to_owned());
        }
        // Check syntax without resolving DNS or opening a socket. Port 0
        // remains valid for callers requesting an ephemeral listener.
        if self.node.listen.parse::<std::net::SocketAddr>().is_err()
            && !self
                .node
                .listen
                .rsplit_once(':')
                .is_some_and(|(host, port)| {
                    !host.is_empty()
                        && host
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                        && port.parse::<u16>().is_ok()
                })
        {
            return Err("node.listen must be host:port or [IPv6]:port".to_owned());
        }
        if !self.paths.root.is_absolute() {
            return Err("paths.root must be absolute".to_owned());
        }
        if let Some(cognition) = &self.cognition {
            cognition.validate()?;
            if self.dialogue.is_none() {
                return Err("cognition requires dialogue configuration".to_owned());
            }
        }
        self.memory_stall.validate()?;
        if let Some(social) = &self.social {
            social.validate()?;
        }
        let mut names = std::collections::HashSet::new();
        for tier in &self.tiers {
            tier.validate_identity_model_aliases()?;
            if !id_ok(&tier.name) || !names.insert(tier.name.as_str()) {
                return Err(format!(
                    "tier name {:?} is invalid or duplicated",
                    tier.name
                ));
            }
            kamimusuhi_resource_http::Endpoint::parse(&tier.base_url, "/chat/completions")
                .map_err(|e| format!("tier {}: {e}", tier.name))?;
            if tier.model.trim().is_empty() || tier.model.chars().any(char::is_control) {
                return Err(format!("tier {}: invalid model id", tier.name));
            }
            if tier
                .auth_env
                .as_deref()
                .is_some_and(|s| s.trim().is_empty() || s.contains(['=', '\0']))
            {
                return Err(format!("tier {}: invalid auth_env name", tier.name));
            }
            if tier.timeout_secs == 0 || tier.probe_interval_secs == 0 {
                return Err(format!("tier {}: intervals must be positive", tier.name));
            }
            if !id_ok(tier.capacity_group()) {
                return Err(format!("tier {}: invalid capacity_group", tier.name));
            }
            let billing = tier
                .billing
                .ok_or_else(|| format!("tier {}: billing must be declared", tier.name))?;
            let valid_price = |value: Option<f64>| value.is_none_or(|v| v.is_finite() && v >= 0.0);
            if !valid_price(tier.input_usd_per_mtok) || !valid_price(tier.output_usd_per_mtok) {
                return Err(format!(
                    "tier {}: prices must be finite and non-negative",
                    tier.name
                ));
            }
            if billing == TierBilling::Metered
                && (tier.input_usd_per_mtok.is_none() || tier.output_usd_per_mtok.is_none())
            {
                return Err(format!(
                    "tier {}: metered tiers require input/output prices for pre-flight cost control",
                    tier.name
                ));
            }
            if billing == TierBilling::FreeTier
                && (tier.input_usd_per_mtok.unwrap_or(0.0) > 0.0
                    || tier.output_usd_per_mtok.unwrap_or(0.0) > 0.0)
            {
                return Err(format!(
                    "tier {}: free_tier must not declare non-zero token prices",
                    tier.name
                ));
            }
        }
        if self.routing.request_timeout_secs == Some(0) || self.routing.capacity_wait_ms > 60_000 {
            return Err("invalid routing request timeout or capacity wait".to_owned());
        }
        for (group, limits) in &self.routing.provider_capacity {
            if !id_ok(group)
                || limits.max_concurrent == Some(0)
                || limits.windows.len() > 8
                || limits.windows.iter().any(|window| {
                    !(1..=31 * 86400).contains(&window.seconds)
                        || window.max_requests == 0
                        || window.max_tokens == Some(0)
                        || window
                            .max_cost_usd
                            .is_some_and(|v| !v.is_finite() || v <= 0.0)
                })
            {
                return Err(format!(
                    "invalid capacity limits for provider group {group:?}"
                ));
            }
        }
        let finite_non_negative = |v: f64| v.is_finite() && v >= 0.0;
        if self.routing.fast_chat_latency_ceiling_ms == 0
            || self.routing.max_completion_tokens_for_cost == 0
            || !finite_non_negative(self.routing.max_request_cost_usd)
            || !finite_non_negative(self.routing.max_session_cost_usd)
            || self.routing.max_request_cost_usd > self.routing.max_session_cost_usd
            || self
                .routing
                .max_daily_cost_usd
                .is_some_and(|v| !finite_non_negative(v))
            || self
                .routing
                .max_monthly_cost_usd
                .is_some_and(|v| !finite_non_negative(v))
        {
            return Err("routing latency/cost limits are invalid".to_owned());
        }
        for peer in &self.peers {
            if !id_ok(&peer.id) {
                return Err(format!("peer id {:?} is invalid", peer.id));
            }
            for url in peer.urls() {
                kamimusuhi_resource_http::Endpoint::parse(url, "/health")
                    .map_err(|e| format!("peer {}: {e}", peer.id))?;
            }
            for cap in &peer.capabilities {
                if !kamimusuhi_node::valid_id(cap) {
                    return Err(format!("peer {}: capability {cap:?} is invalid", peer.id));
                }
            }
        }
        for cap in &self.node.capabilities {
            if !kamimusuhi_node::valid_id(cap) {
                return Err(format!("node.capabilities {cap:?} is invalid"));
            }
        }
        let d = &self.delegation;
        if d.workers == 0
            || d.workers > 8
            || d.max_attempts == 0
            || d.poll_ms < 50
            || d.poll_error_limit == 0
            || d.default_timeout_ms > d.max_timeout_ms
            || d.max_timeout_ms > kamimusuhi_node::MAX_TIMEOUT_MS
            || d.max_queue == 0
            || d.http_timeout_secs == 0
        {
            return Err("delegation limits are invalid".to_owned());
        }
        let mut mcp_names = std::collections::HashSet::new();
        for server in &self.mcp_servers {
            if !id_ok(&server.name) || !mcp_names.insert(server.name.as_str()) {
                return Err(format!(
                    "mcp server name {:?} is invalid or duplicated",
                    server.name
                ));
            }
        }
        for lib in &self.libraries {
            if !id_ok(&lib.name) || !lib.path.is_absolute() {
                return Err(format!("library {:?}: name or path invalid", lib.name));
            }
        }
        for host in &self.tools.http_allow_hosts {
            // Exact hostnames (or IPs) only: a scheme, port, path, wildcard
            // or credential would all silently widen the allowlist.
            let valid = !host.is_empty()
                && host.len() <= 253
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b));
            if !valid {
                return Err(format!(
                    "tools.http_allow_hosts entry {host:?} is not a hostname"
                ));
            }
        }
        for method in &self.tools.http_allow_methods {
            if method.is_empty()
                || method.len() > 16
                || !method.bytes().all(|b| b.is_ascii_uppercase())
            {
                return Err(format!(
                    "tools.http_allow_methods entry {method:?} is not an uppercase method"
                ));
            }
        }
        let mut git_names = std::collections::HashSet::new();
        for repo in &self.tools.git_repositories {
            repo.validate()?;
            if !git_names.insert(&repo.name) {
                return Err("duplicate Git repository name".to_owned());
            }
        }
        let mut service_names = std::collections::HashSet::new();
        for service in &self.tools.services {
            service.validate()?;
            if !service_names.insert(&service.name) {
                return Err("duplicate service name".to_owned());
            }
        }
        if self
            .tools
            .agenthub_token_file
            .as_ref()
            .is_some_and(|p| !p.is_absolute())
        {
            return Err("tools.agenthub_token_file must be absolute".to_owned());
        }
        if let Some(policy) = &self.self_improvement {
            if policy.timeout_secs == 0
                || policy.timeout_secs > 3600
                || policy.tests.is_empty()
                || policy.evaluation.is_empty()
                || policy.tests.iter().chain(&policy.evaluation).any(|cmd| {
                    cmd.is_empty() || cmd[0].is_empty() || cmd.iter().any(|s| s.contains('\0'))
                })
            {
                return Err(
                    "self_improvement requires tests, evaluation and timeout_secs=1..3600"
                        .to_owned(),
                );
            }
            if !self.task_plane.as_ref().is_some_and(|p| {
                p.workspaces
                    .iter()
                    .any(|w| w.name == policy.workspace && w.allow_write)
            }) {
                return Err(
                    "self_improvement.workspace must name an allow_write task workspace".to_owned(),
                );
            }
        }
        if let Some(plane) = &self.task_plane {
            kamimusuhi_runtime::agent_exec::resolve_all(&plane.executors)
                .map_err(|e| format!("task_plane: {e}"))?;
            if plane
                .executors_file
                .iter()
                .chain(&plane.battery_file)
                .any(|p| !p.is_absolute())
            {
                return Err("task_plane.executors_file/battery_file must be absolute".to_owned());
            }
            if let Some(q) = &plane.quota {
                q.validate().map_err(|e| format!("task_plane.quota: {e}"))?;
            }
            if plane
                .sub_agent_budget
                .max_usd_per_root
                .is_some_and(|usd| !usd.is_finite() || usd < 0.0)
            {
                return Err(
                    "task_plane.sub_agent_budget.max_usd_per_root must be finite and non-negative"
                        .to_owned(),
                );
            }
            if plane.workspaces.is_empty()
                || plane.max_concurrent == 0
                || plane.check_interval_secs == 0
            {
                return Err(
                    "task_plane needs workspaces and positive max_concurrent/check_interval_secs"
                        .to_owned(),
                );
            }
            let mut names = std::collections::HashSet::new();
            for ws in &plane.workspaces {
                if !id_ok(&ws.name) || !names.insert(ws.name.as_str()) || !ws.path.is_absolute() {
                    return Err(format!(
                        "task_plane workspace {:?}: name invalid/duplicated or path not absolute",
                        ws.name
                    ));
                }
            }
        }
        if let Some(d) = &self.dialogue {
            if d.max_concurrent == 0 || d.timeout_secs == 0 {
                return Err("dialogue.max_concurrent and timeout_secs must be positive".to_owned());
            }
            if d.dir.as_os_str().is_empty() || d.runtime_binary.as_os_str().is_empty() {
                return Err("dialogue.dir and runtime_binary must be specified".to_owned());
            }
            if d.privacy
                .replace('-', "_")
                .parse::<kamimusuhi_core::routing::PrivacyConstraint>()
                .is_err()
            {
                return Err(
                    "dialogue.privacy must be local-only, no-external-service or unconstrained"
                        .to_owned(),
                );
            }
        }
        let cm = &self.commitments;
        if cm.enabled
            && (cm.tick_secs == 0
                || cm.max_active == 0
                || cm.same_failure_limit == 0
                || cm.stall_note_secs == 0
                || cm.blocked_sleep_secs == 0
                || cm.default_attempts == 0
                || cm.default_time_secs.is_some_and(|t| t == 0)
                || cm.default_usd.is_some_and(|u| !u.is_finite() || u < 0.0))
        {
            return Err("commitments intervals/limits must be positive".to_owned());
        }
        if let Some(subject) = &cm.notify_subject
            && !crate::dialogue::valid_subject(subject)
        {
            return Err("commitments.notify_subject is not a valid dialogue subject".to_owned());
        }
        let ic = &self.intercom;
        if ic.enabled
            && (ic.max_hops == 0
                || ic.send_timeout_secs == 0
                || ic.retry_secs == 0
                || ic.max_attempts == 0
                || ic.per_peer_daily_limit == 0)
        {
            return Err("intercom intervals/limits must be positive".to_owned());
        }
        for id in ic.sisters.keys() {
            if !self.peers.iter().any(|p| &p.id == id) {
                return Err(format!("intercom sister {id:?} is not a configured peer"));
            }
        }
        if let Some(relay) = &ic.relay {
            kamimusuhi_resource_http::Endpoint::parse(&relay.url, "/health")
                .map_err(|e| format!("intercom.relay: {e}"))?;
            if relay.poll_secs == 0 {
                return Err("intercom.relay.poll_secs must be positive".to_owned());
            }
        }
        if let Some(nas) = &self.nas
            && (!nas.root.is_absolute() || nas.marker.contains('/'))
        {
            return Err("nas.root must be absolute and nas.marker a plain file name".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_local_listener_tier_and_dialogue_before_boot() {
        let sample = json!({
            "node":{"id":"test","role":"continuity","listen":"[::1]:7860"},
            "paths":{"root":"/test"},
            "tiers":[{"name":"local","model":"local-test","base_url":"http://127.0.0.1:11434/v1","billing":"local"}],
            "dialogue":{"dir":"/test/data","runtime_binary":"/test/bin","privacy":"local-only"}
        });
        let parse = |raw| serde_json::from_value::<Config>(raw).unwrap().validate();
        parse(sample.clone()).unwrap();
        for (field, value) in [
            ("/node/listen", json!("http://localhost:90")),
            ("/node/listen", json!("localhost:65536")),
            ("/node/listen", json!(":80")),
            ("/tiers/0/model", json!("  ")),
            ("/dialogue/dir", json!("")),
            ("/dialogue/runtime_binary", json!("")),
            ("/dialogue/privacy", json!("internet")),
        ] {
            let mut raw = sample.clone();
            *raw.pointer_mut(field).unwrap() = value;
            assert!(parse(raw).is_err(), "should reject {field}");
        }
        let mut raw = sample;
        raw["node"]["listen"] = json!("localhost:0");
        raw["dialogue"]["privacy"] = json!("no_external_service");
        parse(raw.clone()).unwrap();
        raw["dialogue"]["timeout_secs"] = json!(0);
        assert!(parse(raw).is_err());
    }

    #[test]
    fn provider_capacity_and_tiers_accept_pre_wave8_shapes() {
        let capacity: ProviderCapacityConfig = serde_json::from_value(json!({
            "max_concurrent": 2,
            "windows": [{"seconds": 60, "max_requests": 5}]
        }))
        .expect("old capacity shape");
        assert_eq!(capacity.prepaid_expires_at, None);
        assert_eq!(capacity.windows[0].max_tokens, None);
        assert_eq!(capacity.windows[0].max_cost_usd, None);
        assert_eq!(capacity.windows[0].seconds, 60);
        assert_eq!(capacity.windows[0].max_requests, 5);

        let tier: TierConfig = serde_json::from_value(json!({
            "name": "t", "base_url": "http://example.invalid/v1", "model": "m"
        }))
        .expect("tier defaults");
        assert!(!tier.zdr_ok, "ZDR stays opt-in");
    }

    #[test]
    fn deploy_examples_parse() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/resident");
        for name in [
            "pi.resident.example.json",
            "llm_master.resident.example.json",
        ] {
            let config = Config::load(&root.join(name)).expect(name);
            assert!(!config.tiers.is_empty(), "{name} has tiers");
        }
    }

    #[test]
    fn mac_example_parses_after_substitution() {
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/resident/mac.resident.example.json"),
        )
        .expect("read")
        .replace("@ROOT@", "/tmp/kamimusuhi-node")
        .replace("@HOME@", "/Users/example");
        let config: Config = serde_json::from_str(&text).expect("parses");
        config.validate().expect("valid");
        let plane = config.task_plane.expect("task plane");
        assert!(plane.workspaces[0].allow_write);
    }

    #[test]
    fn agent_executors_example_resolves() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/resident/agent-executors.example.json");
        let executors =
            crate::task_orchestrator::parse_executors_file(&std::fs::read(&path).expect("read"))
                .expect("executors");
        let specs = kamimusuhi_runtime::agent_exec::resolve_all(&executors).expect("resolves");
        assert_eq!(specs.len(), 6);
    }

    #[test]
    fn provider_tiers_example_parses_and_keeps_training_tiers_off_private_memory() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/resident/provider-tiers.example.json");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        let tiers: Vec<TierConfig> = serde_json::from_value(value["tiers"].clone()).expect("tiers");
        for tier in &tiers {
            assert!(tier.billing.is_some(), "{} declares billing", tier.name);
            assert!(tier.auth_env.is_some(), "{} names its key", tier.name);
        }
        let private_ok = |name: &str| {
            tiers
                .iter()
                .find(|t| t.name == name)
                .and_then(|t| t.privacy_ok_for_private_memory)
        };
        assert_eq!(private_ok("gemini"), Some(false));
        assert_eq!(private_ok("openrouter"), Some(false));
        assert_eq!(private_ok("groq"), Some(true));
    }

    #[test]
    fn rejects_bad_ids() {
        let text = r#"{"node":{"id":"a/b","role":"continuity","listen":"127.0.0.1:1"},
                       "paths":{"root":"/tmp/x"}}"#;
        let config: Config = serde_json::from_str(text).expect("parses");
        assert!(config.validate().is_err());
    }
}

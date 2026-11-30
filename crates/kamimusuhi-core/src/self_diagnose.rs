//! Self-diagnosis and sleep/replay scheduling contracts for Wave 5.
//!
//! The diagnosis rules are distilled from `io-system/self_diagnose.py`: an
//! automatic repair is only allowed when a failed attempt cannot make the
//! situation worse. Failures that involve credentials, foreign processes,
//! memory pressure or an unidentified cause are always reported to the
//! operator and never auto-repaired.
//!
//! The sleep contract keeps live dialogue authoritative. A P0 (live) input
//! immediately forces [`CognitiveMode::Wake`] with no replay work, and no
//! proposal origin — including [`ProposalOriginMode::Dream`] — may write
//! canonical state directly. Dream is not fact: every proposal still has to
//! pass the mutation policy and continuity kernel.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Raw failure information gathered from a component boundary.
///
/// Nothing here is interpreted as a command. The fields are evidence used by
/// [`FailureTelemetry::diagnose`] to select a conservative classification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureTelemetry {
    /// Component that reported the failure (for example `sqlite` or `mcp`).
    pub component: String,
    /// Process exit code, when the failure came from a child process.
    pub exit_code: Option<i32>,
    /// Captured standard error.
    pub stderr: String,
    /// Bounded tail of the component log.
    pub log_tail: String,
}

impl FailureTelemetry {
    /// Classify the evidence and derive the only repair that is safe to try.
    ///
    /// The returned diagnosis is deterministic for a given telemetry value.
    #[must_use]
    pub fn diagnose(&self) -> Diagnosis {
        let kind = self.classify();
        Diagnosis {
            kind,
            safe_auto_repair: kind.safe_auto_repair(),
            requires_operator: kind.requires_operator(),
            summary: kind.summary(),
        }
    }

    /// Classify the failure without constructing a full diagnosis.
    ///
    /// Checks are ordered from most dangerous to least dangerous so that a
    /// message containing several signals can never downgrade an
    /// operator-only failure into an automatic repair.
    #[must_use]
    pub fn classify(&self) -> FailureKind {
        let signal = self.signal();

        if matches!(self.exit_code, Some(137) | Some(-9)) || contains_any(&signal, OOM_MARKERS) {
            return FailureKind::OutOfMemory;
        }
        if contains_any(&signal, AUTH_MARKERS) {
            return FailureKind::ProviderAuthExpired;
        }
        if contains_any(&signal, PORT_MARKERS) {
            return FailureKind::PortInUseByOther;
        }
        if is_nas_unmounted(&signal) {
            return FailureKind::NasUnmounted;
        }
        if is_sqlite_lock_or_wal(&signal) {
            return FailureKind::SqliteLockOrWal;
        }
        if is_corrupt_derived_cache(&signal) {
            return FailureKind::CorruptDerivedCache;
        }
        if contains_any(&signal, RATE_LIMIT_MARKERS) {
            return FailureKind::ProviderRateLimited;
        }
        if is_mcp_process_crash(&signal) {
            return FailureKind::McpProcessCrash;
        }

        FailureKind::Unknown
    }

    fn signal(&self) -> String {
        let mut signal = String::with_capacity(
            self.component.len() + self.stderr.len() + self.log_tail.len() + 2,
        );
        signal.push_str(&self.component);
        signal.push('\n');
        signal.push_str(&self.stderr);
        signal.push('\n');
        signal.push_str(&self.log_tail);
        signal.make_ascii_lowercase();
        signal
    }
}

const OOM_MARKERS: &[&str] = &[
    "out of memory",
    "out-of-memory",
    "outofmemory",
    "cannot allocate memory",
    "memory exhausted",
    "oom-kill",
    "oom killer",
    "killed process",
];

const AUTH_MARKERS: &[&str] = &[
    "401",
    "403",
    "unauthorized",
    "forbidden",
    "invalid api key",
    "invalid_api_key",
    "authentication failed",
    "auth failed",
    "token expired",
    "credential expired",
    "oauth expired",
    "expired credentials",
    "not logged in",
];

const PORT_MARKERS: &[&str] = &[
    "address already in use",
    "eaddrinuse",
    "port is already in use",
    "port in use",
    "bind: address already in use",
    "only one usage of each socket address",
];

const RATE_LIMIT_MARKERS: &[&str] = &[
    "429",
    "rate limit",
    "rate-limit",
    "ratelimit",
    "too many requests",
    "quota exceeded",
    "throttled",
];

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn is_nas_unmounted(signal: &str) -> bool {
    contains_any(
        signal,
        &[
            "no such device",
            "stale file handle",
            "not mounted",
            "unmounted",
            "mount point unavailable",
            "mount point is not available",
            "transport endpoint is not connected",
        ],
    ) || (signal.contains("nas")
        && contains_any(
            signal,
            &["unavailable", "unreachable", "disconnected", "missing"],
        ))
}

fn is_sqlite_lock_or_wal(signal: &str) -> bool {
    contains_any(
        signal,
        &[
            "database is locked",
            "database table is locked",
            "sqlite_busy",
            "sqlite3_busy",
            "sqlite locked",
            "wal checkpoint",
            "checkpoint failed",
        ],
    ) || (signal.contains("sqlite")
        && (signal.contains("wal") || signal.contains("busy") || signal.contains("locked")))
}

fn is_corrupt_derived_cache(signal: &str) -> bool {
    (signal.contains("cache")
        && contains_any(
            signal,
            &[
                "corrupt",
                "malformed",
                "checksum mismatch",
                "bad magic",
                "invalid header",
            ],
        ))
        || contains_any(signal, &["derived cache corrupt", "cache corruption"])
}

fn is_mcp_process_crash(signal: &str) -> bool {
    (signal.contains("mcp")
        && contains_any(
            signal,
            &[
                "crash",
                "crashed",
                "exited",
                "terminated",
                "panic",
                "segmentation fault",
                "sigsegv",
                "sigabrt",
                "connection closed",
                "broken pipe",
            ],
        ))
        || contains_any(
            signal,
            &["mcp server crashed", "mcp process exited", "mcp subprocess"],
        )
}

/// Conservative classification of a component failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// SQLite reported a lock, busy or WAL checkpoint problem.
    SqliteLockOrWal,
    /// A rebuildable, derived cache is corrupt.
    CorruptDerivedCache,
    /// An MCP child process crashed or exited unexpectedly.
    McpProcessCrash,
    /// Provider credentials are expired or rejected.
    ProviderAuthExpired,
    /// The provider asked us to slow down.
    ProviderRateLimited,
    /// The requested port is owned by another process.
    PortInUseByOther,
    /// The NAS backing store is not mounted.
    NasUnmounted,
    /// The host or process ran out of memory.
    OutOfMemory,
    /// The evidence does not match a known failure class.
    Unknown,
}

impl FailureKind {
    /// Stable machine-readable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SqliteLockOrWal => "sqlite_lock_or_wal",
            Self::CorruptDerivedCache => "corrupt_derived_cache",
            Self::McpProcessCrash => "mcp_process_crash",
            Self::ProviderAuthExpired => "provider_auth_expired",
            Self::ProviderRateLimited => "provider_rate_limited",
            Self::PortInUseByOther => "port_in_use_by_other",
            Self::NasUnmounted => "nas_unmounted",
            Self::OutOfMemory => "out_of_memory",
            Self::Unknown => "unknown",
        }
    }

    /// The one repair that cannot worsen a failure if it fails.
    ///
    /// Credential renewal, killing a foreign process and operating under
    /// memory pressure deliberately have no automatic variant.
    pub const fn safe_auto_repair(self) -> Option<SafeRepairAction> {
        match self {
            Self::SqliteLockOrWal => Some(SafeRepairAction::WalCheckpoint),
            Self::CorruptDerivedCache => Some(SafeRepairAction::RebuildDerivedCache),
            Self::McpProcessCrash => Some(SafeRepairAction::RestartMcpServer),
            Self::ProviderRateLimited => Some(SafeRepairAction::FallbackProviderTier),
            Self::NasUnmounted => Some(SafeRepairAction::SpoolToLocalDisk),
            Self::ProviderAuthExpired
            | Self::PortInUseByOther
            | Self::OutOfMemory
            | Self::Unknown => None,
        }
    }

    /// Whether the exact classification must be reported to a human.
    pub const fn requires_operator(self) -> bool {
        matches!(
            self,
            Self::ProviderAuthExpired | Self::PortInUseByOther | Self::OutOfMemory | Self::Unknown
        )
    }

    fn summary(self) -> String {
        match self.safe_auto_repair() {
            Some(action) => format!(
                "{}; safe auto-repair permitted: {}",
                self.description(),
                action.as_str()
            ),
            None => format!("{}; operator attention required", self.description()),
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::SqliteLockOrWal => "SQLite is locked or its WAL/checkpoint needs attention",
            Self::CorruptDerivedCache => "a derived cache is corrupt",
            Self::McpProcessCrash => "an MCP child process crashed",
            Self::ProviderAuthExpired => "provider authentication has expired",
            Self::ProviderRateLimited => "the provider is rate limiting requests",
            Self::PortInUseByOther => "the requested port belongs to another process",
            Self::NasUnmounted => "the NAS backing store is not mounted",
            Self::OutOfMemory => "the host or process is under memory pressure",
            Self::Unknown => "the failure cause is not recognized",
        }
    }
}

impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Repairs that are safe to attempt because failure leaves the system in a
/// no-worse state. None of them changes credentials or foreign processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafeRepairAction {
    /// Ask SQLite to checkpoint the WAL without deleting user data.
    WalCheckpoint,
    /// Rebuild a cache that is explicitly derived and disposable.
    RebuildDerivedCache,
    /// Restart only our own MCP child process.
    RestartMcpServer,
    /// Move to a lower provider tier without changing credentials.
    FallbackProviderTier,
    /// Write to local disk while the NAS is unavailable.
    SpoolToLocalDisk,
}

impl SafeRepairAction {
    /// Stable machine-readable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WalCheckpoint => "wal_checkpoint",
            Self::RebuildDerivedCache => "rebuild_derived_cache",
            Self::RestartMcpServer => "restart_mcp_server",
            Self::FallbackProviderTier => "fallback_provider_tier",
            Self::SpoolToLocalDisk => "spool_to_local_disk",
        }
    }
}

impl fmt::Display for SafeRepairAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classification plus the permitted response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    pub kind: FailureKind,
    pub safe_auto_repair: Option<SafeRepairAction>,
    pub requires_operator: bool,
    pub summary: String,
}

/// Cognitive state of the individual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CognitiveMode {
    /// Serving live dialogue and other foreground work.
    Wake,
    /// Idle but ready; light background maintenance only.
    Rest,
    /// Consolidating while live demand is absent.
    Sleep,
    /// Replaying and recombining experience; never canonical by itself.
    Dream,
}

impl CognitiveMode {
    /// Stable machine-readable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wake => "wake",
            Self::Rest => "rest",
            Self::Sleep => "sleep",
            Self::Dream => "dream",
        }
    }
}

impl fmt::Display for CognitiveMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a proposal was produced. Origin never grants write authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOriginMode {
    /// Produced during ordinary awake cognition.
    Awake,
    /// Produced by an asynchronous background task.
    Background,
    /// Produced while consolidating sleeping state.
    Sleep,
    /// Produced by replay/dream recombination.
    Dream,
}

impl ProposalOriginMode {
    /// Dream is not fact.
    ///
    /// This always returns `false`: every proposal, from every origin, must
    /// pass the mutation policy and continuity kernel before it can become
    /// canonical state.
    #[must_use]
    pub const fn may_write_canonical_directly(&self) -> bool {
        false
    }

    /// Stable machine-readable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Awake => "awake",
            Self::Background => "background",
            Self::Sleep => "sleep",
            Self::Dream => "dream",
        }
    }
}

impl fmt::Display for ProposalOriginMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inputs that decide the next cognitive mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SleepScheduleInput {
    /// Seconds since the last live interaction.
    pub idle_secs: u64,
    /// Accumulated consolidation debt in the range 0.0..=1.0.
    pub consolidation_debt: f64,
    /// Whether live dialogue (priority zero) is active.
    pub p0_active: bool,
    /// Remaining background cognitive budget.
    pub remaining_budget_ms: u64,
}

/// Decision produced by [`SleepScheduler`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepDecision {
    pub mode: CognitiveMode,
    pub reason: String,
    pub max_replay_items: u32,
}

/// Deterministic mode selection for rest, sleep and dream.
///
/// The thresholds are intentionally simple contract defaults; callers may
/// replace the scheduler in a later wave, but the P0 preemption rule is
/// invariant across implementations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SleepScheduler;

impl SleepScheduler {
    pub const fn new() -> Self {
        Self
    }

    /// Select the next mode and the amount of replay work it may perform.
    #[must_use]
    pub fn next_mode(&self, input: &SleepScheduleInput) -> SleepDecision {
        if input.p0_active {
            return SleepDecision {
                mode: CognitiveMode::Wake,
                reason: "live dialogue is active; background cognition preempted".to_owned(),
                max_replay_items: 0,
            };
        }

        if input.remaining_budget_ms == 0 {
            return SleepDecision {
                mode: CognitiveMode::Wake,
                reason: "no cognitive budget remains for background work".to_owned(),
                max_replay_items: 0,
            };
        }

        let debt = normalize_debt(input.consolidation_debt);

        if input.idle_secs < REST_IDLE_SECS {
            return SleepDecision {
                mode: CognitiveMode::Wake,
                reason: "recent activity; stay ready for live dialogue".to_owned(),
                max_replay_items: 0,
            };
        }

        if input.idle_secs < SLEEP_IDLE_SECS {
            return SleepDecision {
                mode: CognitiveMode::Rest,
                reason: "short idle window; run only light maintenance".to_owned(),
                max_replay_items: 0,
            };
        }

        if debt >= DREAM_DEBT && input.idle_secs >= DREAM_IDLE_SECS {
            return SleepDecision {
                mode: CognitiveMode::Dream,
                reason: "deep idle with high consolidation debt; replay and recombine".to_owned(),
                max_replay_items: replay_capacity(input.remaining_budget_ms, DREAM_REPLAY_COST_MS),
            };
        }

        if debt >= SLEEP_DEBT {
            return SleepDecision {
                mode: CognitiveMode::Sleep,
                reason: "sustained idle with consolidation debt; consolidate experience".to_owned(),
                max_replay_items: replay_capacity(input.remaining_budget_ms, SLEEP_REPLAY_COST_MS),
            };
        }

        SleepDecision {
            mode: CognitiveMode::Rest,
            reason: "idle without consolidation debt; remain quiet".to_owned(),
            max_replay_items: 0,
        }
    }
}

const REST_IDLE_SECS: u64 = 120;
const SLEEP_IDLE_SECS: u64 = 900;
const DREAM_IDLE_SECS: u64 = 3_600;
const SLEEP_DEBT: f64 = 0.5;
const DREAM_DEBT: f64 = 0.85;
const MAX_REPLAY_ITEMS: u32 = 64;
const SLEEP_REPLAY_COST_MS: u64 = 500;
const DREAM_REPLAY_COST_MS: u64 = 250;

fn normalize_debt(debt: f64) -> f64 {
    if debt.is_nan() {
        0.0
    } else {
        debt.clamp(0.0, 1.0)
    }
}

fn replay_capacity(budget_ms: u64, cost_ms: u64) -> u32 {
    let items = budget_ms / cost_ms;
    u32::try_from(items)
        .unwrap_or(u32::MAX)
        .min(MAX_REPLAY_ITEMS)
}

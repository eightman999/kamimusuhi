//! Admission for provider accounts shared by several chat tiers.
//!
//! Rolling windows live in memory once hydrated from SQLite. `admit()` is an
//! O(1) in-memory check plus one WAL write, so the hot path is never a set of
//! `SELECT`s. SQLite remains the crash-consistent, restart-persistent ledger.
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(test)]
use rusqlite::TransactionBehavior;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::config::{ProviderCapacityConfig, ProviderRequestWindow};

const RETENTION_SECS: i64 = 31 * 86400;
/// Consecutive-429 backoff never exceeds this bench.
const MAX_COOLDOWN_SECS: u64 = 24 * 60 * 60;
/// A prepaid quota expiring within this horizon starts to look urgent.
const PREPAID_URGENCY_HORIZON_SECS: u64 = 30 * 86400;
/// In-memory buckets / SQLite rows are trimmed in batches, not per call.
const TRIM_EVERY: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    Busy,
    RateLimited,
    WindowExhausted,
    LedgerUnavailable,
}

impl Denied {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Busy => "capacity_busy",
            Self::RateLimited => "capacity_cooldown",
            Self::WindowExhausted => "capacity_window_exhausted",
            Self::LedgerUnavailable => "capacity_ledger_unavailable",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Admission {
    in_flight: usize,
    max_concurrent: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    windows: Vec<WindowUsage>,
}

/// A microsecond read of one provider group, safe to call before dispatch.
/// It never waits for a slot and never performs a write.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct CapacityPeek {
    pub in_flight: usize,
    pub max_concurrent: Option<usize>,
    pub cooling_down: bool,
    pub window_exhausted: bool,
    /// 0.0 (nothing left) ..= 1.0 (all configured windows empty).
    pub min_headroom_ratio: f64,
    /// 0.0 (no prepaid quota / far expiry) ..= 1.0 (expired or expiring).
    pub prepaid_urgency: f64,
}

impl CapacityPeek {
    /// True when the concurrency cap is fully used (queued fallback, not an
    /// eligibility disqualifier).
    pub fn is_busy(&self) -> bool {
        self.max_concurrent.is_some_and(|cap| self.in_flight >= cap)
    }
}

impl Default for CapacityPeek {
    fn default() -> Self {
        Self {
            in_flight: 0,
            max_concurrent: None,
            cooling_down: false,
            window_exhausted: false,
            min_headroom_ratio: 1.0,
            prepaid_urgency: 0.0,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct CapacityStatus {
    in_flight: usize,
    waiting: usize,
    cooldown_remaining_ms: Option<u64>,
    headroom_ratio: f64,
    window_exhausted: bool,
}

#[derive(Clone, Debug, Serialize)]
struct WindowUsage {
    seconds: u64,
    remaining_requests: u32,
}

#[derive(Default)]
struct Group {
    in_flight: usize,
    next_ticket: u64,
    waiters: VecDeque<u64>,
    cooldown: Option<Instant>,
    /// Consecutive upstream 429s. Reset by the next completed success.
    cooldown_streak: u32,
    limits: ProviderCapacityConfig,
    window: WindowState,
}

impl Group {
    fn cooling_down(&self, now: Instant) -> bool {
        self.cooldown.is_some_and(|until| until > now)
    }

    /// Escalating backoff: base × 2^(streak-1), capped. A burst of 429s
    /// backs off quickly; one successful completion resets the streak.
    fn apply_cooldown(&mut self, base: Duration, now: Instant) {
        self.cooldown_streak = self.cooldown_streak.saturating_add(1).min(8);
        let factor = 1u64 << (self.cooldown_streak - 1).min(8);
        let seconds = base
            .as_secs()
            .max(1)
            .saturating_mul(factor)
            .min(MAX_COOLDOWN_SECS);
        if let Some(until) = now.checked_add(Duration::from_secs(seconds)) {
            self.cooldown = Some(self.cooldown.map_or(until, |old| old.max(until)));
        }
    }
}

/// Cumulative counters. Every in-memory bucket stores the running total, so
/// a window is `total - baseline_before(cutoff)` with one binary search.
#[derive(Clone, Copy, Debug, Default)]
struct Totals {
    requests: u64,
    tokens: u64,
    cost_micros: u64,
}

impl Totals {
    fn saturating_add(self, other: Self) -> Self {
        Self {
            requests: self.requests.saturating_add(other.requests),
            tokens: self.tokens.saturating_add(other.tokens),
            cost_micros: self.cost_micros.saturating_add(other.cost_micros),
        }
    }

    fn saturating_sub(self, other: Self) -> Self {
        Self {
            requests: self.requests.saturating_sub(other.requests),
            tokens: self.tokens.saturating_sub(other.tokens),
            cost_micros: self.cost_micros.saturating_sub(other.cost_micros),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    at: i64,
    cumulative: Totals,
}

#[derive(Default)]
struct WindowState {
    hydrated: bool,
    buckets: Vec<Bucket>,
    ops: u32,
}

impl WindowState {
    fn last_at(&self) -> Option<i64> {
        self.buckets.last().map(|bucket| bucket.at)
    }

    fn total(&self) -> Totals {
        self.buckets
            .last()
            .map_or(Totals::default(), |bucket| bucket.cumulative)
    }

    /// Keep counting if the wall clock moves backwards, including after a
    /// restart (the ledger's newest bucket may be in the future).
    fn clamp_now(&self, now: i64) -> i64 {
        self.last_at().map_or(now, |last| now.max(last))
    }

    fn baseline_before(&self, cutoff: i64) -> Totals {
        let index = self.buckets.partition_point(|bucket| bucket.at < cutoff);
        if index == 0 {
            Totals::default()
        } else {
            self.buckets[index - 1].cumulative
        }
    }

    fn used(&self, seconds: u64, now: i64) -> Totals {
        let cutoff = now.saturating_sub(i64::try_from(seconds).unwrap_or(i64::MAX));
        self.total().saturating_sub(self.baseline_before(cutoff))
    }

    fn exhausted(&self, windows: &[ProviderRequestWindow], now: i64) -> bool {
        windows.iter().any(|window| {
            let used = self.used(window.seconds, now);
            used.requests >= u64::from(window.max_requests)
                || window.max_tokens.is_some_and(|max| used.tokens >= max)
                || window
                    .max_cost_usd
                    .is_some_and(|max| used.cost_micros >= usd_micros(max))
        })
    }

    fn min_headroom(&self, windows: &[ProviderRequestWindow], now: i64) -> f64 {
        windows.iter().fold(1.0f64, |min, window| {
            let used = self.used(window.seconds, now);
            let mut ratio = remaining_ratio(f64::from(window.max_requests), used.requests as f64);
            if let Some(max) = window.max_tokens {
                ratio = ratio.min(remaining_ratio(max as f64, used.tokens as f64));
            }
            if let Some(max) = window.max_cost_usd {
                ratio = ratio.min(remaining_ratio(
                    usd_micros(max) as f64,
                    used.cost_micros as f64,
                ));
            }
            min.min(ratio)
        })
    }

    fn record(&mut self, now: i64, totals: Totals) {
        if let Some(last) = self.buckets.last_mut()
            && last.at == now
        {
            last.cumulative = last.cumulative.saturating_add(totals);
            return;
        }
        let cumulative = self.total().saturating_add(totals);
        self.buckets.push(Bucket {
            at: now,
            cumulative,
        });
    }

    fn reserve_request(&mut self, now: i64) {
        self.record(
            now,
            Totals {
                requests: 1,
                ..Totals::default()
            },
        );
    }

    fn usage(&self, windows: &[ProviderRequestWindow], now: i64) -> Vec<WindowUsage> {
        windows
            .iter()
            .map(|window| {
                let used = self.used(window.seconds, now);
                WindowUsage {
                    seconds: window.seconds,
                    remaining_requests: window
                        .max_requests
                        .saturating_sub(u32::try_from(used.requests).unwrap_or(u32::MAX)),
                }
            })
            .collect()
    }

    fn hydrate(
        &mut self,
        ledger: &Connection,
        group: &str,
        max_seconds: u64,
        now: i64,
    ) -> rusqlite::Result<()> {
        if self.hydrated {
            return Ok(());
        }
        let cutoff = now.saturating_sub(i64::try_from(max_seconds).unwrap_or(i64::MAX));
        let baseline = ledger
            .query_row(
                "SELECT at, requests, tokens, cost_micros FROM provider_capacity_v2
                 WHERE provider=?1 AND at<?2 ORDER BY at DESC LIMIT 1",
                params![group, cutoff],
                bucket_from_row,
            )
            .optional()?;
        let mut statement = ledger.prepare(
            "SELECT at, requests, tokens, cost_micros FROM provider_capacity_v2
             WHERE provider=?1 AND at>=?2 ORDER BY at ASC",
        )?;
        let rows = statement.query_map(params![group, cutoff], bucket_from_row)?;
        self.buckets.clear();
        if let Some(bucket) = baseline {
            self.buckets.push(bucket);
        }
        for row in rows {
            self.buckets.push(row?);
        }
        self.hydrated = true;
        Ok(())
    }

    /// One WAL write of the newest cumulative bucket. Batched by second:
    /// concurrent admits in the same second share an `ON CONFLICT` update.
    fn persist(&self, ledger: &Connection, group: &str) -> rusqlite::Result<()> {
        let Some(bucket) = self.buckets.last() else {
            return Ok(());
        };
        let count = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        ledger.execute(
            "INSERT INTO provider_capacity_v2(provider, at, requests, tokens, cost_micros)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(provider, at) DO UPDATE SET
                requests=excluded.requests,
                tokens=excluded.tokens,
                cost_micros=excluded.cost_micros",
            params![
                group,
                bucket.at,
                count(bucket.cumulative.requests),
                count(bucket.cumulative.tokens),
                count(bucket.cumulative.cost_micros)
            ],
        )?;
        Ok(())
    }

    /// Keep every bucket inside the largest window plus the single bucket
    /// before its cutoff (the subtraction baseline).
    fn prune(&mut self, max_seconds: u64, now: i64) {
        let cutoff = now.saturating_sub(i64::try_from(max_seconds).unwrap_or(i64::MAX));
        let first_kept = self
            .buckets
            .partition_point(|bucket| bucket.at < cutoff)
            .saturating_sub(1);
        if first_kept > 0 {
            self.buckets.drain(..first_kept);
        }
    }
}

fn bucket_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bucket> {
    let number = |index: usize| -> rusqlite::Result<u64> {
        Ok(u64::try_from(row.get::<_, i64>(index)?).unwrap_or(0))
    };
    Ok(Bucket {
        at: row.get(0)?,
        cumulative: Totals {
            requests: number(1)?,
            tokens: number(2)?,
            cost_micros: number(3)?,
        },
    })
}

fn remaining_ratio(max: f64, used: f64) -> f64 {
    if max <= 0.0 || !max.is_finite() {
        0.0
    } else {
        ((max - used) / max).clamp(0.0, 1.0)
    }
}

fn usd_micros(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        0
    } else {
        // A positive sub-micro charge still occupies one micro so a positive
        // configured window limit can never be rounded down to zero.
        ((usd * 1_000_000.0).round().min(u64::MAX as f64) as u64).max(1)
    }
}

fn prepaid_urgency(expires_at: Option<u64>, now: u64) -> f64 {
    let Some(expires_at) = expires_at else {
        return 0.0;
    };
    let remaining = expires_at.saturating_sub(now);
    if remaining == 0 {
        return 1.0;
    }
    (1.0 - remaining as f64 / PREPAID_URGENCY_HORIZON_SECS as f64).clamp(0.0, 1.0)
}

#[derive(Default)]
struct State {
    groups: BTreeMap<String, Group>,
    ledger: Option<Connection>,
}

pub(crate) struct ProviderCapacity {
    path: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

static UNLIMITED: ProviderCapacityConfig = ProviderCapacityConfig {
    max_concurrent: None,
    windows: Vec::new(),
    prepaid_expires_at: None,
};

impl ProviderCapacity {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn status(&self) -> BTreeMap<String, CapacityStatus> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let wall = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
        state
            .groups
            .iter()
            .map(|(name, group)| {
                let (headroom_ratio, window_exhausted) =
                    if group.limits.windows.is_empty() || !group.window.hydrated {
                        (1.0, false)
                    } else {
                        let at = group.window.clamp_now(wall);
                        (
                            group.window.min_headroom(&group.limits.windows, at),
                            group.window.exhausted(&group.limits.windows, at),
                        )
                    };
                (
                    name.clone(),
                    CapacityStatus {
                        in_flight: group.in_flight,
                        waiting: group.waiters.len(),
                        cooldown_remaining_ms: group.cooldown.filter(|until| *until > now).map(
                            |until| {
                                u64::try_from(until.duration_since(now).as_millis())
                                    .unwrap_or(u64::MAX)
                            },
                        ),
                        headroom_ratio,
                        window_exhausted,
                    },
                )
            })
            .collect()
    }

    /// Fast, non-blocking capacity snapshot for routing decisions. The first
    /// call per process hydrates the rolling window from SQLite; later calls
    /// are a handful of in-memory binary searches under the same mutex.
    pub(crate) fn peek(&self, name: &str, limits: Option<&ProviderCapacityConfig>) -> CapacityPeek {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { groups, ledger } = &mut *state;
        let group = groups.entry(name.to_owned()).or_default();
        if let Some(limits) = limits {
            group.limits = limits.clone();
        }
        let now = Instant::now();
        let mut peek = CapacityPeek {
            in_flight: group.in_flight,
            max_concurrent: group.limits.max_concurrent,
            cooling_down: group.cooling_down(now),
            window_exhausted: false,
            min_headroom_ratio: 1.0,
            prepaid_urgency: prepaid_urgency(
                group.limits.prepaid_expires_at,
                crate::util::unix_now(),
            ),
        };
        if group.limits.windows.is_empty() {
            return peek;
        }
        let windows = group.limits.windows.clone();
        let max_seconds = windows
            .iter()
            .map(|window| window.seconds)
            .max()
            .unwrap_or(0);
        let at = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
        let Ok(connection) = ensure_ledger(ledger, &self.path) else {
            return peek;
        };
        if group
            .window
            .hydrate(connection, name, max_seconds, at)
            .is_err()
        {
            return peek;
        }
        let at = group.window.clamp_now(at);
        peek.window_exhausted = group.window.exhausted(&windows, at);
        peek.min_headroom_ratio = group.window.min_headroom(&windows, at);
        peek
    }

    /// Charge post-completion token/spend consumption against the rolling
    /// windows. Also completes the 429 backoff cycle: success resets it.
    pub(crate) fn record_usage(
        &self,
        name: &str,
        limits: Option<&ProviderCapacityConfig>,
        tokens: u64,
        cost_usd: f64,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { groups, ledger } = &mut *state;
        let group = groups.entry(name.to_owned()).or_default();
        group.cooldown_streak = 0;
        if let Some(limits) = limits {
            group.limits = limits.clone();
        }
        let windows = group.limits.windows.clone();
        let tracks_usage = windows
            .iter()
            .any(|window| window.max_tokens.is_some() || window.max_cost_usd.is_some());
        let cost_micros = usd_micros(cost_usd);
        if !tracks_usage || (tokens == 0 && cost_micros == 0) {
            return;
        }
        let max_seconds = windows
            .iter()
            .map(|window| window.seconds)
            .max()
            .unwrap_or(0);
        let at = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
        let Ok(connection) = ensure_ledger(ledger, &self.path) else {
            return;
        };
        if group
            .window
            .hydrate(connection, name, max_seconds, at)
            .is_err()
        {
            return;
        }
        let at = group.window.clamp_now(at);
        group.window.record(
            at,
            Totals {
                requests: 0,
                tokens,
                cost_micros,
            },
        );
        group.window.prune(max_seconds, at);
        let _ = group.window.persist(connection, name);
    }

    /// With no deadline this never queues behind a full group. The router
    /// considers alternatives first, then can wait in FIFO order for a slot.
    pub(crate) fn acquire<'a>(
        &'a self,
        name: &'a str,
        limits: Option<&'a ProviderCapacityConfig>,
        wait_until: Option<Instant>,
    ) -> Result<Lease<'a>, Denied> {
        let limits = limits.unwrap_or(&UNLIMITED);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut ticket = None;
        loop {
            let now = Instant::now();
            let State { groups, ledger } = &mut *state;
            let group = groups.entry(name.to_owned()).or_default();
            group.limits = limits.clone();
            let window_exhausted = if limits.windows.is_empty() {
                false
            } else {
                let max_seconds = limits
                    .windows
                    .iter()
                    .map(|window| window.seconds)
                    .max()
                    .unwrap_or(0);
                let at = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
                match ensure_ledger(ledger, &self.path)
                    .ok()
                    .and_then(|conn| group.window.hydrate(conn, name, max_seconds, at).ok())
                {
                    Some(()) => {
                        let at = group.window.clamp_now(at);
                        group.window.exhausted(&limits.windows, at)
                    }
                    None => false,
                }
            };
            let denial = if group.cooling_down(now) {
                Some(Denied::RateLimited)
            } else if window_exhausted {
                Some(Denied::WindowExhausted)
            } else if wait_until.is_some_and(|until| until <= now) {
                Some(Denied::Busy)
            } else {
                let at_head = group.waiters.front().copied() == ticket;
                if at_head
                    && limits
                        .max_concurrent
                        .is_none_or(|cap| group.in_flight < cap)
                {
                    group.in_flight += 1;
                    if ticket.is_some() {
                        group.waiters.pop_front();
                        self.changed.notify_all();
                    }
                    return Ok(Lease {
                        owner: self,
                        group: name,
                        limits,
                    });
                }
                if wait_until.is_none() {
                    return Err(Denied::Busy);
                }
                None
            };
            if let Some(denied) = denial {
                if let Some(ticket) = ticket {
                    group.waiters.retain(|id| *id != ticket);
                    self.changed.notify_all();
                }
                return Err(denied);
            }
            if ticket.is_none() {
                let id = group.next_ticket;
                group.next_ticket = id.wrapping_add(1);
                group.waiters.push_back(id);
                ticket = Some(id);
            }
            let timeout = wait_until
                .expect("bounded queue")
                .saturating_duration_since(now);
            state = self
                .changed
                .wait_timeout(state, timeout)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

pub(crate) struct Lease<'a> {
    owner: &'a ProviderCapacity,
    group: &'a str,
    limits: &'a ProviderCapacityConfig,
}

impl Lease<'_> {
    /// Reserve quota after local policy checks, before sending a request.
    /// A failed or timed-out call can still have consumed upstream quota.
    pub(crate) fn admit(&self) -> Result<Admission, Denied> {
        let mut state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { groups, ledger } = &mut *state;
        let group = groups.get_mut(self.group).expect("leased capacity group");
        group.limits = self.limits.clone();
        if group.cooling_down(Instant::now()) {
            return Err(Denied::RateLimited);
        }
        let in_flight = group.in_flight;
        if self.limits.windows.is_empty() {
            return Ok(Admission {
                in_flight,
                max_concurrent: self.limits.max_concurrent,
                windows: Vec::new(),
            });
        }
        let windows = self.limits.windows.clone();
        let max_seconds = windows
            .iter()
            .map(|window| window.seconds)
            .max()
            .unwrap_or(0);
        let at = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
        let connection = ensure_ledger(ledger, &self.owner.path)?;
        group
            .window
            .hydrate(connection, self.group, max_seconds, at)
            .map_err(|_| Denied::LedgerUnavailable)?;
        let at = group.window.clamp_now(at);
        group.window.prune(max_seconds, at);
        if group.window.exhausted(&windows, at) {
            return Err(Denied::WindowExhausted);
        }
        group.window.reserve_request(at);
        let usage = group.window.usage(&windows, at);
        group
            .window
            .persist(connection, self.group)
            .map_err(|_| Denied::LedgerUnavailable)?;
        group.window.ops = group.window.ops.wrapping_add(1);
        if group.window.ops % TRIM_EVERY == 0 {
            group.window.prune(max_seconds, at);
            let _ = trim_ledger(connection, self.group, at);
        }
        Ok(Admission {
            in_flight,
            max_concurrent: self.limits.max_concurrent,
            windows: usage,
        })
    }

    /// Record an upstream backoff while this attempt still holds its slot.
    /// Consecutive 429s escalate the bench; `record_usage` resets the streak.
    pub(crate) fn cool_down(&self, duration: Duration) {
        let now = Instant::now();
        let mut state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
        let group = state
            .groups
            .get_mut(self.group)
            .expect("leased capacity group");
        group.apply_cooldown(duration, now);
        self.owner.changed.notify_all();
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
        let group = state
            .groups
            .get_mut(self.group)
            .expect("leased capacity group");
        group.in_flight -= 1;
        if !group.waiters.is_empty() {
            self.owner.changed.notify_all();
        }
    }
}

fn ensure_ledger<'a>(
    slot: &'a mut Option<Connection>,
    path: &Path,
) -> Result<&'a mut Connection, Denied> {
    if slot.is_none() {
        *slot = Some(open_ledger(path).ok_or(Denied::LedgerUnavailable)?);
    }
    Ok(slot.as_mut().expect("opened ledger"))
}

fn open_ledger(path: &Path) -> Option<Connection> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    let db = Connection::open(path).ok()?;
    db.busy_timeout(Duration::from_millis(50)).ok()?;
    // WAL + NORMAL keeps each admission crash-consistent without an fsync
    // per call; the OS page cache already holds the WAL.
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS provider_capacity (
            provider TEXT NOT NULL, at INTEGER NOT NULL, cumulative INTEGER NOT NULL,
            PRIMARY KEY(provider, at)) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS provider_capacity_v2 (
            provider TEXT NOT NULL, at INTEGER NOT NULL, requests INTEGER NOT NULL,
            tokens INTEGER NOT NULL, cost_micros INTEGER NOT NULL,
            PRIMARY KEY(provider, at)) WITHOUT ROWID;",
    )
    .ok()?;
    // One-time import of request counts written by the previous ledger
    // format. Mixing formats would break the cumulative invariant, so only
    // an empty v2 table is populated.
    let legacy: i64 = db
        .query_row("SELECT COUNT(*) FROM provider_capacity", [], |row| {
            row.get(0)
        })
        .ok()?;
    let current: i64 = db
        .query_row("SELECT COUNT(*) FROM provider_capacity_v2", [], |row| {
            row.get(0)
        })
        .ok()?;
    if current == 0 && legacy > 0 {
        let _ = db.execute(
            "INSERT OR IGNORE INTO provider_capacity_v2(provider, at, requests, tokens, cost_micros)
             SELECT provider, at, cumulative, 0, 0 FROM provider_capacity",
            [],
        );
    }
    Some(db)
}

/// Drop rows outside the retention horizon, always keeping the newest row so
/// the cumulative baseline survives a long idle period.
fn trim_ledger(ledger: &Connection, group: &str, now: i64) -> rusqlite::Result<()> {
    let cutoff = now.saturating_sub(RETENTION_SECS);
    ledger.execute(
        "DELETE FROM provider_capacity_v2 WHERE provider=?1 AND at<?2
         AND at < (SELECT MAX(at) FROM provider_capacity_v2 WHERE provider=?1)",
        params![group, cutoff],
    )?;
    Ok(())
}

// Legacy SQL-only reservation retained for the historical unit test and as
// documentation of the cumulative-bucket invariant.
#[cfg(test)]
fn reserve(
    ledger: &mut Connection,
    group: &str,
    windows: &[ProviderRequestWindow],
    now: i64,
) -> rusqlite::Result<Option<Vec<WindowUsage>>> {
    let tx = ledger.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let latest: Option<(i64, i64)> = tx
        .query_row(
            "SELECT at, cumulative FROM provider_capacity WHERE provider=?1 ORDER BY at DESC LIMIT 1",
            [group],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (latest_at, total) = latest.unwrap_or((now, 0));
    // Keep counting if the wall clock moves backwards, including after a restart.
    let now = now.max(latest_at);
    let before = |cutoff: i64| -> rusqlite::Result<Option<(i64, i64)>> {
        tx.query_row(
            "SELECT at, cumulative FROM provider_capacity WHERE provider=?1 AND at<?2 ORDER BY at DESC LIMIT 1",
            params![group, cutoff],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    };
    let mut usage = Vec::with_capacity(windows.len());
    for window in windows {
        let (_, baseline) = before(now.saturating_sub(window.seconds as i64))?.unwrap_or((0, 0));
        let used = u32::try_from(total.saturating_sub(baseline)).unwrap_or(u32::MAX);
        if used >= window.max_requests {
            return Ok(None);
        }
        usage.push(WindowUsage {
            seconds: window.seconds,
            remaining_requests: window.max_requests - used - 1,
        });
    }
    if let Some((oldest, _)) = before(now.saturating_sub(RETENTION_SECS))? {
        tx.execute(
            "DELETE FROM provider_capacity WHERE provider=?1 AND at<?2",
            params![group, oldest],
        )?;
    }
    let cumulative = total.checked_add(1).ok_or(rusqlite::Error::InvalidQuery)?;
    tx.execute(
        "INSERT INTO provider_capacity(provider, at, cumulative) VALUES (?1, ?2, ?3)
         ON CONFLICT(provider,at) DO UPDATE SET cumulative=excluded.cumulative",
        params![group, now, cumulative],
    )?;
    tx.commit()?;
    Ok(Some(usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(seconds: u64, max_requests: u32) -> ProviderRequestWindow {
        ProviderRequestWindow {
            seconds,
            max_requests,
            max_tokens: None,
            max_cost_usd: None,
        }
    }

    #[test]
    fn rolling_windows_are_shared_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quota.sqlite");
        let windows = [window(5, 1), window(60, 2)];
        let mut ledger = open_ledger(&path).unwrap();
        let first = reserve(&mut ledger, "a", &windows, 100).unwrap().unwrap();
        assert_eq!(first[0].remaining_requests, 0);
        assert_eq!(first[1].remaining_requests, 1);
        assert!(reserve(&mut ledger, "a", &windows, 99).unwrap().is_none());
        assert!(reserve(&mut ledger, "b", &windows, 100).unwrap().is_some());
        drop(ledger);

        let mut ledger = open_ledger(&path).unwrap();
        assert!(reserve(&mut ledger, "a", &windows, 105).unwrap().is_none());
        assert!(reserve(&mut ledger, "a", &windows, 106).unwrap().is_some());
        assert!(reserve(&mut ledger, "a", &windows, 112).unwrap().is_none());
        assert!(reserve(&mut ledger, "a", &windows, 161).unwrap().is_some());
    }

    #[test]
    fn queued_acquisition_reserves_the_next_slot_before_new_arrivals() {
        let dir = tempfile::tempdir().unwrap();
        let capacity = ProviderCapacity::new(dir.path().join("quota.sqlite"));
        let limits = ProviderCapacityConfig {
            max_concurrent: Some(1),
            windows: Vec::new(),
            prepaid_expires_at: None,
        };
        let holding = capacity.acquire("shared", Some(&limits), None).unwrap();
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let (capacity, limits) = (&capacity, &limits);
            scope.spawn(move || {
                let lease = capacity.acquire(
                    "shared",
                    Some(limits),
                    Some(Instant::now() + Duration::from_secs(3)),
                );
                send.send(lease.unwrap()).unwrap();
            });
            let limit = Instant::now() + Duration::from_secs(2);
            while capacity.state.lock().unwrap().groups["shared"]
                .waiters
                .is_empty()
            {
                assert!(Instant::now() < limit);
                std::thread::yield_now();
            }
            drop(holding);
            assert_eq!(
                capacity.acquire("shared", Some(limits), None).err(),
                Some(Denied::Busy)
            );
            let lease = receive.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(lease.admit().unwrap().in_flight, 1);
            drop(lease);
        });
        assert!(capacity.acquire("shared", Some(&limits), None).is_ok());
    }

    #[test]
    fn in_memory_windows_enforce_requests_tokens_and_spend() {
        let dir = tempfile::tempdir().unwrap();
        let capacity = ProviderCapacity::new(dir.path().join("quota.sqlite"));
        let limits = ProviderCapacityConfig {
            max_concurrent: None,
            windows: vec![ProviderRequestWindow {
                seconds: 60,
                max_requests: 10,
                max_tokens: Some(1_000),
                max_cost_usd: Some(0.01),
            }],
            prepaid_expires_at: None,
        };
        let lease = capacity.acquire("p", Some(&limits), None).unwrap();
        assert!(lease.admit().is_ok());
        drop(lease);
        capacity.record_usage("p", Some(&limits), 1_000, 0.0);
        let peek = capacity.peek("p", Some(&limits));
        assert!(peek.window_exhausted, "token ceiling reached");
        assert_eq!(peek.min_headroom_ratio, 0.0);
        // The TOCTOU guard denies window-exhausted groups at acquire time.
        let denied = capacity.acquire("p", Some(&limits), None).err();
        assert_eq!(denied, Some(Denied::WindowExhausted));
    }

    #[test]
    fn cooldown_backoff_escalates_and_resets_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let capacity = ProviderCapacity::new(dir.path().join("quota.sqlite"));
        let limits = ProviderCapacityConfig::default();
        capacity.peek("p", Some(&limits));
        let apply = |capacity: &ProviderCapacity| -> (u32, Duration) {
            let mut state = capacity.state.lock().unwrap();
            let group = state.groups.get_mut("p").unwrap();
            let now = Instant::now();
            group.cooldown = None;
            group.apply_cooldown(Duration::from_secs(4), now);
            (
                group.cooldown_streak,
                group.cooldown.unwrap().saturating_duration_since(now),
            )
        };
        assert_eq!(apply(&capacity).0, 1);
        let (streak, bench) = apply(&capacity);
        assert_eq!(streak, 2);
        assert!(bench >= Duration::from_secs(8), "escalated to {bench:?}");
        for _ in 0..32 {
            let (_, bench) = apply(&capacity);
            assert!(bench <= Duration::from_secs(MAX_COOLDOWN_SECS));
        }

        // A completed success resets the streak; the next base stays base.
        capacity.record_usage("p", Some(&limits), 0, 0.0);
        let streak = capacity
            .state
            .lock()
            .unwrap()
            .groups
            .get("p")
            .map(|group| group.cooldown_streak);
        assert_eq!(streak, Some(0));
    }

    #[test]
    fn reopened_ledger_hydrates_request_and_token_windows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quota.sqlite");
        let limits = ProviderCapacityConfig {
            max_concurrent: None,
            windows: vec![ProviderRequestWindow {
                seconds: 3_600,
                max_requests: 5,
                max_tokens: Some(1_000),
                max_cost_usd: None,
            }],
            prepaid_expires_at: None,
        };
        let capacity = ProviderCapacity::new(path.clone());
        let lease = capacity.acquire("p", Some(&limits), None).unwrap();
        lease.admit().unwrap();
        drop(lease);
        capacity.record_usage("p", Some(&limits), 700, 0.0);
        drop(capacity);

        let reopened = ProviderCapacity::new(path);
        let peek = reopened.peek("p", Some(&limits));
        assert!(!peek.window_exhausted);
        assert!(peek.min_headroom_ratio < 1.0);
        reopened.record_usage("p", Some(&limits), 300, 0.0);
        assert!(reopened.peek("p", Some(&limits)).window_exhausted);
    }

    #[test]
    fn concurrent_acquire_and_admit_never_exceeds_window_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let capacity = std::sync::Arc::new(ProviderCapacity::new(dir.path().join("race.sqlite")));
        let limits = std::sync::Arc::new(ProviderCapacityConfig {
            max_concurrent: Some(8),
            windows: vec![ProviderRequestWindow {
                seconds: 60,
                max_requests: 1,
                max_tokens: None,
                max_cost_usd: None,
            }],
            prepaid_expires_at: None,
        });
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let cap = std::sync::Arc::clone(&capacity);
            let lim = std::sync::Arc::clone(&limits);
            let bar = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                bar.wait();
                match cap.acquire("burst", Some(lim.as_ref()), None) {
                    Ok(lease) => lease.admit().is_ok(),
                    Err(_) => false,
                }
            }));
        }
        let admitted: usize = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(
            admitted, 1,
            "at most 1 concurrent caller may consume remaining=1 window"
        );
        assert!(matches!(
            capacity.acquire("burst", Some(limits.as_ref()), None),
            Err(Denied::WindowExhausted)
        ));
    }
}

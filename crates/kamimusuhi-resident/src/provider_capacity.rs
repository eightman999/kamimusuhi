//! Admission for provider accounts shared by several chat tiers.
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::config::{ProviderCapacityConfig, ProviderRequestWindow};

const RETENTION_SECS: i64 = 31 * 86400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Denied {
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

#[derive(Serialize)]
pub(crate) struct CapacityStatus {
    in_flight: usize,
    waiting: usize,
    cooldown_remaining_ms: Option<u64>,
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
}

impl Group {
    fn cooling_down(&self, now: Instant) -> bool {
        self.cooldown.is_some_and(|until| until > now)
    }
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
        state
            .groups
            .iter()
            .map(|(name, group)| {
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
                    },
                )
            })
            .collect()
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
            let group = state.groups.entry(name.to_owned()).or_default();
            let denial = if group.cooling_down(now) {
                Some(Denied::RateLimited)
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
        let group = &state.groups[self.group];
        if group.cooling_down(Instant::now()) {
            return Err(Denied::RateLimited);
        }
        let in_flight = group.in_flight;
        let mut windows = Vec::new();
        if !self.limits.windows.is_empty() {
            if state.ledger.is_none() {
                state.ledger =
                    Some(open_ledger(&self.owner.path).ok_or(Denied::LedgerUnavailable)?);
            }
            let now = i64::try_from(crate::util::unix_now()).unwrap_or(i64::MAX);
            windows = reserve(
                state.ledger.as_mut().expect("opened ledger"),
                self.group,
                &self.limits.windows,
                now,
            )
            .map_err(|_| Denied::LedgerUnavailable)?
            .ok_or(Denied::WindowExhausted)?;
        }
        Ok(Admission {
            in_flight,
            max_concurrent: self.limits.max_concurrent,
            windows,
        })
    }

    /// Record an upstream backoff while this attempt still holds its slot.
    pub(crate) fn cool_down(&self, duration: Duration) {
        let Some(until) = Instant::now().checked_add(duration) else {
            return;
        };
        let mut state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
        let group = state
            .groups
            .get_mut(self.group)
            .expect("leased capacity group");
        group.cooldown = Some(group.cooldown.map_or(until, |old| old.max(until)));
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

fn open_ledger(path: &Path) -> Option<Connection> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    let db = Connection::open(path).ok()?;
    db.busy_timeout(Duration::from_millis(50)).ok()?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS provider_capacity (
            provider TEXT NOT NULL, at INTEGER NOT NULL, cumulative INTEGER NOT NULL,
            PRIMARY KEY(provider, at)) WITHOUT ROWID;",
    )
    .ok()?;
    Some(db)
}

// The cumulative total in each second lets a rolling window use two index
// lookups, even for a heavily used account with a month of history. Keep the
// last bucket before the retention cutoff as the subtraction baseline.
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

    #[test]
    fn rolling_windows_are_shared_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quota.sqlite");
        let windows = [
            ProviderRequestWindow {
                seconds: 5,
                max_requests: 1,
            },
            ProviderRequestWindow {
                seconds: 60,
                max_requests: 2,
            },
        ];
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
}

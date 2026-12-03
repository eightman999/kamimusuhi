//! Task-plane bookkeeping: the cost ledger that enforces quotas, and the
//! outcome history that evaluation and routing read.
//!
//! The ledger counts a task when it is admitted (so parallel delegations
//! cannot overshoot a task quota) and adds its tokens and cost when it
//! finishes. A cost that is neither reported nor estimable is counted as
//! `unpriced`, never as zero. Both files live in `current_state/`; the
//! history is also spooled to `logs/task-history/` for the NAS.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use kamimusuhi_runtime::agent_exec::Quota;
use kamimusuhi_runtime::agent_exec::history::{Feedback, HistoryRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::util::{atomic_write, utc_date};

/// Key for totals over every executor.
pub const TOTAL: &str = "_total";
const KEEP_DAYS: usize = 62;
const KEEP_MONTHS: usize = 24;
/// History lines read back (newest).
const HISTORY_WINDOW: usize = 10_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub tasks: u64,
    pub usd: f64,
    pub tokens: u64,
    /// Tasks whose cost could be neither read nor estimated.
    pub unpriced: u64,
}

impl Usage {
    fn add(&mut self, other: &Self) {
        self.tasks += other.tasks;
        self.usd += other.usd;
        self.tokens += other.tokens;
        self.unpriced += other.unpriced;
    }
}

type Buckets = BTreeMap<String, BTreeMap<String, Usage>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Ledger {
    #[serde(default)]
    days: Buckets,
    #[serde(default)]
    months: Buckets,
}

/// Where a reservation was booked, so settling lands in the same period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub executor: String,
    pub day: String,
    pub month: String,
}

pub struct CostLedger {
    path: PathBuf,
    ledger: Mutex<Ledger>,
}

fn total(bucket: Option<&BTreeMap<String, Usage>>) -> Usage {
    let mut sum = Usage::default();
    for usage in bucket.into_iter().flat_map(BTreeMap::values) {
        sum.add(usage);
    }
    sum
}

fn check(scope: &str, quota: &Quota, day: &Usage, month: &Usage) -> Result<(), String> {
    let over = |what: &str, used: String, limit: String| {
        Err(format!("{scope} の上限に達している: {what} {used}/{limit}"))
    };
    if let Some(max) = quota.max_tasks_per_day
        && day.tasks >= max
    {
        return over("今日のタスク数", day.tasks.to_string(), max.to_string());
    }
    if let Some(max) = quota.max_tasks_per_month
        && month.tasks >= max
    {
        return over("今月のタスク数", month.tasks.to_string(), max.to_string());
    }
    if let Some(max) = quota.max_usd_per_day
        && day.usd >= max
    {
        return over("今日の費用", format!("${:.4}", day.usd), format!("${max}"));
    }
    if let Some(max) = quota.max_usd_per_month
        && month.usd >= max
    {
        return over(
            "今月の費用",
            format!("${:.4}", month.usd),
            format!("${max}"),
        );
    }
    if let Some(max) = quota.max_tokens_per_day
        && day.tokens >= max
    {
        return over("今日のトークン", day.tokens.to_string(), max.to_string());
    }
    Ok(())
}

impl CostLedger {
    pub fn load(path: PathBuf) -> Self {
        let ledger = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            ledger: Mutex::new(ledger),
        }
    }

    fn save(&self, ledger: &mut Ledger) {
        while ledger.days.len() > KEEP_DAYS {
            ledger.days.pop_first();
        }
        while ledger.months.len() > KEEP_MONTHS {
            ledger.months.pop_first();
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(ledger) {
            let _ = atomic_write(&self.path, &bytes);
        }
    }

    /// Admit one task for `executor` unless a quota is used up.
    pub fn reserve(
        &self,
        executor: &str,
        executor_quota: &Quota,
        total_quota: &Quota,
        now: u64,
    ) -> Result<Reservation, String> {
        let day = utc_date(now);
        let month = day[..7].to_owned();
        let mut guard = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        let ledger = &mut *guard;
        let mine = |b: &Buckets, k: &str| {
            b.get(k)
                .and_then(|m| m.get(executor))
                .cloned()
                .unwrap_or_default()
        };
        check(
            executor,
            executor_quota,
            &mine(&ledger.days, &day),
            &mine(&ledger.months, &month),
        )?;
        check(
            "Task Plane 全体",
            total_quota,
            &total(ledger.days.get(&day)),
            &total(ledger.months.get(&month)),
        )?;
        for (bucket, key) in [(&mut ledger.days, &day), (&mut ledger.months, &month)] {
            bucket
                .entry(key.clone())
                .or_default()
                .entry(executor.to_owned())
                .or_default()
                .tasks += 1;
        }
        self.save(ledger);
        Ok(Reservation {
            executor: executor.to_owned(),
            day,
            month,
        })
    }

    /// Book what a finished task used. `refund` returns the reservation
    /// of a task that never started.
    pub fn settle(
        &self,
        reservation: &Reservation,
        usd: Option<f64>,
        tokens: Option<u64>,
        refund: bool,
    ) {
        let mut guard = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        let ledger = &mut *guard;
        for (bucket, key) in [
            (&mut ledger.days, &reservation.day),
            (&mut ledger.months, &reservation.month),
        ] {
            let usage = bucket
                .entry(key.clone())
                .or_default()
                .entry(reservation.executor.clone())
                .or_default();
            if refund {
                usage.tasks = usage.tasks.saturating_sub(1);
                continue;
            }
            match usd {
                Some(v) if v.is_finite() && v >= 0.0 => usage.usd += v,
                _ => usage.unpriced += 1,
            }
            usage.tokens += tokens.unwrap_or(0);
        }
        self.save(ledger);
    }

    /// Today and this month per executor, with the configured quotas.
    pub fn view(&self, now: u64, quotas: &BTreeMap<String, Quota>) -> Value {
        let day = utc_date(now);
        let month = day[..7].to_owned();
        let ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        json!({
            "day": day,
            "month": month,
            "today": ledger.days.get(&day).cloned().unwrap_or_default(),
            "this_month": ledger.months.get(&month).cloned().unwrap_or_default(),
            "quotas": quotas,
        })
    }
}

/// Append-only outcome history and feedback.
pub struct HistoryStore {
    history: FileCache<HistoryRecord>,
    feedback: FileCache<Feedback>,
    lock: Mutex<()>,
}

/// Both files as of one read. Cloning it copies two handles, no data.
#[derive(Clone)]
pub struct HistorySnapshot {
    pub records: Arc<Vec<HistoryRecord>>,
    pub feedback: Arc<Vec<Feedback>>,
}

/// One JSONL file and its parsed lines, as of the stamp they were read
/// at. Kept in step with the file by (mtime, length) and by our own
/// appends, so a read parses only after a change.
struct FileCache<T> {
    path: PathBuf,
    entry: RwLock<Entry<T>>,
}

struct Entry<T> {
    /// `None` = the file did not exist.
    stamp: Option<Stamp>,
    data: Arc<Vec<T>>,
}

impl<T> Default for Entry<T> {
    fn default() -> Self {
        Self {
            stamp: None,
            data: Arc::default(),
        }
    }
}

/// (length, mtime) of a file: enough to notice a change without opening it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    mtime: Option<SystemTime>,
}

fn file_stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp {
        len: meta.len(),
        mtime: meta.modified().ok(),
    })
}

/// Append `value` as one line; whether it was written whole.
fn append_line(path: &Path, value: &impl Serialize) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut line) = serde_json::to_string(value) else {
        return false;
    };
    line.push('\n');
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return false;
    };
    file.write_all(line.as_bytes()).is_ok()
}

fn read_lines<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(HISTORY_WINDOW)..]
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Read the file into an entry. Stamped before reading: a write that
/// lands in between leaves the stamp older than the file, so the next
/// read looks again rather than trusting this one.
fn read_entry<T: for<'de> Deserialize<'de>>(path: &Path) -> Entry<T> {
    Entry {
        stamp: file_stamp(path),
        data: Arc::new(read_lines(path)),
    }
}

impl<T> FileCache<T>
where
    T: Serialize + for<'de> Deserialize<'de>,
{
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            entry: RwLock::new(Entry::default()),
        }
    }

    /// Whether `entry` still describes the file.
    fn unchanged(&self, entry: &Entry<T>) -> bool {
        entry.stamp == file_stamp(&self.path)
    }

    /// The parsed lines if the file is unchanged since they were read.
    fn cached(&self) -> Option<Arc<Vec<T>>> {
        let entry = self.entry.read().unwrap_or_else(|p| p.into_inner());
        self.unchanged(&entry).then(|| Arc::clone(&entry.data))
    }

    /// Read the file into the cache; its parsed lines. The file is read
    /// and parsed before the lock is taken, so readers wait only for
    /// the swap.
    fn refresh(&self) -> Arc<Vec<T>> {
        let read = read_entry(&self.path);
        let data = Arc::clone(&read.data);
        *self.entry.write().unwrap_or_else(|p| p.into_inner()) = read;
        data
    }

    /// The parsed lines, reading the file only if it changed since.
    fn get(&self) -> Arc<Vec<T>> {
        self.cached().unwrap_or_else(|| self.refresh())
    }

    /// Append `value` as one line and, when the cache described the file
    /// before, read it back so it does after. A cache that was already
    /// behind stays behind: the next read catches it up.
    fn append(&self, value: &T) {
        let in_sync = self.unchanged(&self.entry.read().unwrap_or_else(|p| p.into_inner()));
        if append_line(&self.path, value) && in_sync {
            self.refresh();
        }
    }
}

impl HistoryStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            history: FileCache::new(dir.join("task-history.jsonl")),
            feedback: FileCache::new(dir.join("task-feedback.jsonl")),
            lock: Mutex::new(()),
        }
    }

    pub fn record(&self, record: &HistoryRecord) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.history.append(record);
    }

    pub fn feedback(&self, feedback: &Feedback) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.feedback.append(feedback);
    }

    /// Both files as of now, without copying them. Each file is parsed
    /// once per change, not once per call.
    pub fn snapshot(&self) -> HistorySnapshot {
        if let (Some(records), Some(feedback)) = (self.history.cached(), self.feedback.cached()) {
            return HistorySnapshot { records, feedback };
        }
        // A file changed: wait for any append in flight, as every read
        // used to, then read what is still stale.
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        HistorySnapshot {
            records: self.history.get(),
            feedback: self.feedback.get(),
        }
    }

    /// Owned copies of both files (see [`Self::snapshot`] for a shared read).
    pub fn load(&self) -> (Vec<HistoryRecord>, Vec<Feedback>) {
        let snapshot = self.snapshot();
        (snapshot.records.to_vec(), snapshot.feedback.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamimusuhi_runtime::agent_exec::history::{FeedbackSource, Verdict};
    use kamimusuhi_runtime::agent_exec::{AgentBilling, TaskKind};
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    fn rec(id: &str) -> HistoryRecord {
        HistoryRecord {
            task_id: id.to_owned(),
            at: 1,
            task_kind: TaskKind::Research,
            executor: "fake".to_owned(),
            model: Some("fake-1".to_owned()),
            billing: AgentBilling::Local,
            succeeded: true,
            duration_ms: 10,
            tool_calls: 0,
            tokens: None,
            usd: None,
            files_touched: 0,
            eval: None,
            shadow_choice: None,
            root_id: None,
            parent_id: None,
            depth: 0,
        }
    }

    fn fb(id: &str) -> Feedback {
        Feedback {
            task_id: id.to_owned(),
            at: 2,
            verdict: Verdict::Reject,
            note: None,
            source: FeedbackSource::Operator,
        }
    }

    fn line<T: Serialize>(value: &T) -> String {
        format!("{}\n", serde_json::to_string(value).expect("json"))
    }

    /// Both files read straight from disk: the uncached path, which the
    /// cache must be indistinguishable from.
    fn from_disk(store: &HistoryStore) -> (Vec<HistoryRecord>, Vec<Feedback>) {
        (
            read_lines(&store.history.path),
            read_lines(&store.feedback.path),
        )
    }

    fn check(store: &HistoryStore) {
        let expected = from_disk(store);
        assert_eq!(store.load(), expected);
        assert_eq!(store.load(), expected, "a repeated read differs");
        let snapshot = store.snapshot();
        assert_eq!(
            (snapshot.records.to_vec(), snapshot.feedback.to_vec()),
            expected
        );
    }

    fn ids(records: &[HistoryRecord]) -> Vec<&str> {
        records.iter().map(|r| r.task_id.as_str()).collect()
    }

    #[test]
    fn history_cache_reads_exactly_like_the_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = HistoryStore::new(dir.path().to_path_buf());
        let (history, feedback) = (&store.history.path, &store.feedback.path);

        // Missing files read as empty; a record starts them.
        check(&store);
        store.record(&rec("a"));
        store.feedback(&fb("a"));
        check(&store);

        // External edits: fewer lines, then malformed ones among the rest
        // and no trailing newline, which swallows the next record as it
        // always did.
        std::fs::write(history, line(&rec("b"))).unwrap();
        std::fs::write(feedback, line(&fb("b"))).unwrap();
        check(&store);
        std::fs::write(
            history,
            format!(
                "not json\n{}{}",
                line(&rec("c")),
                serde_json::to_string(&rec("d")).unwrap()
            ),
        )
        .unwrap();
        check(&store);
        store.record(&rec("e"));
        check(&store);
        assert_eq!(ids(&store.load().0), vec!["c"]);

        // A record while the cache is behind is still written, and the
        // next read catches up.
        std::fs::write(history, line(&rec("stale"))).unwrap();
        store.record(&rec("late"));
        check(&store);
        assert_eq!(ids(&store.load().0), vec!["stale", "late"]);

        // The same length but other bytes: seen once the mtime moves.
        std::fs::write(feedback, line(&fb("aaaa"))).unwrap();
        check(&store);
        let same_length = line(&fb("bbbb"));
        assert_eq!(std::fs::read(feedback).unwrap().len(), same_length.len());
        std::fs::write(feedback, &same_length).unwrap();
        File::options()
            .write(true)
            .open(feedback)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(600))
            .unwrap();
        check(&store);
        assert_eq!(store.load().1[0].task_id, "bbbb");

        // A deleted file reads as empty, and a record starts it over.
        std::fs::remove_file(feedback).unwrap();
        check(&store);
        assert!(store.load().1.is_empty());
        store.feedback(&fb("f"));
        check(&store);
        assert_eq!(store.load().1[0].task_id, "f");

        // Only the newest `HISTORY_WINDOW` raw lines are read, and an
        // append past the window keeps it there.
        let text: String = (0..HISTORY_WINDOW + 5)
            .map(|i| line(&rec(&format!("w{i}"))))
            .collect();
        std::fs::write(history, text).unwrap();
        check(&store);
        store.record(&rec("past"));
        check(&store);
        let (records, _) = store.load();
        assert_eq!(records.len(), HISTORY_WINDOW);
        assert_eq!(records[0].task_id, "w6");
        assert_eq!(records.last().unwrap().task_id, "past");
    }

    #[test]
    fn quotas_block_at_the_limit_and_unknown_cost_is_not_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ledger.json");
        let ledger = CostLedger::load(path.clone());
        let quota = Quota {
            max_tasks_per_day: Some(2),
            ..Quota::default()
        };
        let none = Quota::default();
        let a = ledger
            .reserve("devin", &quota, &none, 86_400)
            .expect("first");
        let b = ledger
            .reserve("devin", &quota, &none, 86_400)
            .expect("second");
        let err = ledger
            .reserve("devin", &quota, &none, 86_400)
            .expect_err("third");
        assert!(err.contains("2/2"), "{err}");
        // Another executor is not limited by devin's quota…
        ledger
            .reserve("opencode", &quota, &none, 86_400)
            .expect("other");
        // …but the node-wide one covers everyone.
        let total_quota = Quota {
            max_tasks_per_day: Some(3),
            ..Quota::default()
        };
        assert!(ledger.reserve("cc", &none, &total_quota, 86_400).is_err());

        ledger.settle(&a, None, Some(100), false);
        ledger.settle(&b, Some(0.25), Some(50), false);
        let reloaded = CostLedger::load(path);
        let view = reloaded.view(86_400, &BTreeMap::new());
        assert_eq!(view["today"]["devin"]["tasks"], 2);
        assert_eq!(view["today"]["devin"]["unpriced"], 1);
        assert_eq!(view["today"]["devin"]["usd"], 0.25);
        assert_eq!(view["today"]["devin"]["tokens"], 150);

        let usd_quota = Quota {
            max_usd_per_day: Some(0.2),
            ..Quota::default()
        };
        assert!(
            reloaded
                .reserve("devin", &usd_quota, &none, 86_400)
                .is_err()
        );
        // A refund returns a task that never started.
        let r = reloaded
            .reserve("opencode", &none, &none, 86_400)
            .expect("r");
        reloaded.settle(&r, None, None, true);
        assert_eq!(
            reloaded.view(86_400, &BTreeMap::new())["today"]["opencode"]["tasks"],
            1
        );
    }
}

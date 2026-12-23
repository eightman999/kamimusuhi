//! Connection lifecycle and durability policy.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use kamimusuhi_core::continuity::{ContinuityError, ContinuityHead, ContinuityStore, Individual};
use kamimusuhi_core::ids::{IdGenerator, RandomIdGenerator, SchemaVersion};
use kamimusuhi_core::time::{Clock, Clocks};
use rusqlite::{Connection, OpenFlags};

use crate::error::map_sqlite;
use crate::failpoints::{Failpoint, FailpointHook};
use crate::migrations;

/// Runtime-tunable knobs. None of these change identity semantics.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// How long a writer waits for the SQLite lock before reporting
    /// `ContinuityError::Contended`.
    pub busy_timeout: Duration,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_secs(5),
        }
    }
}

/// Single-writer SQLite canonical store.
///
/// One connection guarded by a mutex: every canonical write goes through one
/// serialized path, and `BEGIN IMMEDIATE` takes the SQLite write lock up
/// front so a second process cannot interleave.
pub struct SqliteStore {
    conn: Mutex<Connection>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    schema_version: SchemaVersion,
    failpoint_hook: Option<Arc<dyn FailpointHook>>,
}

impl fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteStore")
            .field("schema_version", &self.schema_version)
            .field("failpoint_hook", &self.failpoint_hook.is_some())
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Inspect a single-individual store without running migrations, creating
    /// a database or claiming a writer epoch. Keep the normal recovery checks
    /// in one SQLite snapshot, even when the resident is handling a turn.
    pub fn inspect_continuity(
        path: &Path,
    ) -> Result<(Individual, ContinuityHead), ContinuityError> {
        let snapshot = Self::open_read_snapshot(path)?;
        let [individual] = snapshot.individuals()?[..] else {
            return Err(ContinuityError::Corrupt {
                detail: "expected exactly one individual".to_owned(),
            });
        };
        let head = snapshot.load_head(individual.individual_id)?;
        Ok((individual, head))
    }

    /// Hold one read transaction until this store is dropped. For short
    /// reports only: a long-lived reader would delay WAL checkpointing.
    pub fn open_read_snapshot(path: &Path) -> Result<Self, ContinuityError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(map_sqlite)?;
        conn.execute_batch("BEGIN DEFERRED").map_err(map_sqlite)?;
        let schema_version = migrations::current_version(&conn)?;
        if schema_version != migrations::SUPPORTED_SCHEMA_VERSION {
            return Err(ContinuityError::Backend {
                message: "diagnostics require a database matching this build".to_owned(),
            });
        }
        Ok(Self {
            conn: Mutex::new(conn),
            clock: Clocks::system().wall,
            ids: Arc::new(RandomIdGenerator),
            schema_version,
            failpoint_hook: None,
        })
    }

    /// Open (creating if needed) and migrate a database file.
    ///
    /// Fails closed if the file records a schema newer than this build, if the
    /// required pragmas cannot be verified, or if the file is not a real file
    /// (in-memory databases cannot provide WAL durability).
    pub fn open(
        path: impl AsRef<Path>,
        config: &StoreConfig,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Result<Self, ContinuityError> {
        let mut conn = Connection::open(path).map_err(map_sqlite)?;
        conn.busy_timeout(config.busy_timeout).map_err(map_sqlite)?;
        apply_and_verify_pragmas(&conn)?;
        let schema_version = migrations::migrate(&mut conn, clock.now_utc())?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS evidence_records_by_individual_source_kind
             ON evidence_records(individual_id, source_id, kind);

             CREATE TRIGGER IF NOT EXISTS trg_state_records_invariant_insert
             BEFORE INSERT ON state_records
             BEGIN
                 SELECT CASE
                     WHEN NEW.supersedes_state_record_id = NEW.state_record_id THEN
                         RAISE(ABORT, 'state_records cannot supersede itself')
                     WHEN (NEW.lifecycle_state = 'superseded') != (NEW.superseded_by_state_record_id IS NOT NULL) THEN
                         RAISE(ABORT, 'superseded lifecycle requires superseded_by_state_record_id')
                 END;
             END;

             CREATE TRIGGER IF NOT EXISTS trg_state_records_invariant_update
             BEFORE UPDATE ON state_records
             BEGIN
                 SELECT CASE
                     WHEN NEW.supersedes_state_record_id = NEW.state_record_id THEN
                         RAISE(ABORT, 'state_records cannot supersede itself')
                     WHEN (NEW.lifecycle_state = 'superseded') != (NEW.superseded_by_state_record_id IS NOT NULL) THEN
                         RAISE(ABORT, 'superseded lifecycle requires superseded_by_state_record_id')
                 END;
             END;

             CREATE TRIGGER IF NOT EXISTS trg_state_record_usage_non_negative_insert
             BEFORE INSERT ON state_record_usage
             WHEN NEW.use_count < 0
             BEGIN
                 SELECT RAISE(ABORT, 'state_record_usage.use_count must be non-negative');
             END;

             CREATE TRIGGER IF NOT EXISTS trg_state_record_usage_non_negative_update
             BEFORE UPDATE ON state_record_usage
             WHEN NEW.use_count < 0
             BEGIN
                 SELECT RAISE(ABORT, 'state_record_usage.use_count must be non-negative');
             END;

             CREATE TRIGGER IF NOT EXISTS trg_c0_proposals_confidence_bounds_insert
             BEFORE INSERT ON c0_proposals
             WHEN NEW.confidence IS NOT NULL AND (NEW.confidence < 0.0 OR NEW.confidence > 1.0)
             BEGIN
                 SELECT RAISE(ABORT, 'c0_proposals.confidence must be in [0.0, 1.0]');
             END;

             CREATE TRIGGER IF NOT EXISTS trg_c0_proposals_confidence_bounds_update
             BEFORE UPDATE ON c0_proposals
             WHEN NEW.confidence IS NOT NULL AND (NEW.confidence < 0.0 OR NEW.confidence > 1.0)
             BEGIN
                 SELECT RAISE(ABORT, 'c0_proposals.confidence must be in [0.0, 1.0]');
             END;

             CREATE TRIGGER IF NOT EXISTS trg_utterance_index_map_no_ephemeral
             BEFORE INSERT ON utterance_index_map
             WHEN EXISTS (
                 SELECT 1 FROM evidence_records
                 WHERE evidence_id = NEW.evidence_id
                   AND retention_class != 'standard'
             )
             BEGIN
                 SELECT RAISE(ABORT, 'ephemeral evidence cannot enter utterance_index_map');
             END;",
        )
        .map_err(map_sqlite)?;
        Ok(Self {
            conn: Mutex::new(conn),
            clock,
            ids,
            schema_version,
            failpoint_hook: None,
        })
    }

    /// Test harness only: inject failures/crashes at fixed points of the
    /// activation transaction. Production code never sets a hook.
    pub fn with_failpoint_hook(mut self, hook: Arc<dyn FailpointHook>) -> Self {
        self.failpoint_hook = Some(hook);
        self
    }

    pub fn schema_version(&self) -> SchemaVersion {
        self.schema_version
    }

    /// Names of user tables, sorted. For inspection and schema tests.
    pub fn table_names(&self) -> Result<Vec<String>, ContinuityError> {
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .map_err(map_sqlite)?;
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_sqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite)?;
        Ok(names)
    }

    pub(crate) fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    pub(crate) fn ids(&self) -> &dyn IdGenerator {
        self.ids.as_ref()
    }

    pub(crate) fn conn(&self) -> Result<MutexGuard<'_, Connection>, ContinuityError> {
        self.conn.lock().map_err(|_| ContinuityError::Backend {
            message: "store mutex poisoned by an earlier panic".to_owned(),
        })
    }

    pub(crate) fn failpoint(&self, point: Failpoint) -> Result<(), ContinuityError> {
        match &self.failpoint_hook {
            Some(hook) => hook
                .hit(point)
                .map_err(|triggered| ContinuityError::Backend {
                    message: triggered.to_string(),
                }),
            None => Ok(()),
        }
    }
}

fn apply_and_verify_pragmas(conn: &Connection) -> Result<(), ContinuityError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;",
    )
    .map_err(map_sqlite)?;

    let foreign_keys: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .map_err(map_sqlite)?;
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(map_sqlite)?;
    let synchronous: i64 = conn
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .map_err(map_sqlite)?;

    let mut problems = Vec::new();
    if foreign_keys != 1 {
        problems.push("foreign_keys is not ON".to_owned());
    }
    if !journal_mode.eq_ignore_ascii_case("wal") {
        problems.push(format!("journal_mode is {journal_mode:?}, expected wal"));
    }
    // 2 = FULL, 3 = EXTRA; both satisfy the phase-1 policy.
    if synchronous < 2 {
        problems.push(format!("synchronous is {synchronous}, expected FULL"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(ContinuityError::Backend {
            message: format!("durability pragmas not satisfied: {}", problems.join("; ")),
        })
    }
}

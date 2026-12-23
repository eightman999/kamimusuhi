//! Opening a runtime directory.
//!
//! The rule this module exists to enforce: **identity comes back from the
//! canonical database, or the command fails.** There is no path here that
//! reacts to a missing, corrupt or unreadable runtime by creating a fresh
//! individual. `init` creates one only when the database holds none; every
//! other entry point resumes what is already there or refuses.
//!
//! A runtime directory holds three separable things, and only the first is
//! canonical:
//!
//! ```text
//! kamimusuhi.sqlite   canonical state: identity, lineage, evidence, memory, Library
//! runtime.json        infrastructure: which fake fills which cognitive slot
//! trace.jsonl         observability: append-only, owns nothing
//! writer.lock         coordination: serializes writer claims across processes
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kamimusuhi_core::continuity::{
    ContinuityError, ContinuityHead, ContinuityKernel, ContinuityStore, Individual, NewIndividual,
    WriterIdentity,
};
use kamimusuhi_core::genome::{Genome, Phenotype};
use kamimusuhi_core::ids::{
    BootId, CommitId, IdGenerator, IndividualId, NodeId, RandomIdGenerator, SchemaVersion,
};
use kamimusuhi_core::lineage::{
    LineageAdoption, LineageError, LineageExport, LineageRelation, compare_lineage,
};
use kamimusuhi_core::mutation::{MutationDecision, MutationProposal};
use kamimusuhi_core::self_model::SelfMutationPolicyV1;
use kamimusuhi_core::time::{Clock, Clocks, MonotonicClock};
use kamimusuhi_core::trace::{TraceCorrelation, TraceEventKind};
use kamimusuhi_store_sqlite::{SqliteStore, StoreConfig};
use kamimusuhi_testkit::{FixedClock, FixedIdGenerator};

use crate::config::RuntimeConfig;
use crate::error::RuntimeError;
use crate::trace::{JsonlTraceSink, TraceRecorder};

/// The kernel the runtime drives. Owns the store; everything else reaches
/// storage through [`Runtime::store`].
pub type RuntimeKernel = ContinuityKernel<SqliteStore, SelfMutationPolicyV1, Arc<dyn Clock>>;

/// Which clock the runtime runs on.
///
/// Separate from the ID seed because the two answer different questions. A
/// reproducible fixture wants the same IDs every run; it does not necessarily
/// want to claim that every operation took zero time. Once real network calls
/// exist, a pinned clock would make every latency zero and every timeout
/// untestable, so determinism of identity and determinism of time have to be
/// selectable independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockMode {
    /// Real wall and monotonic time.
    #[default]
    System,
    /// Pinned wall clock at the planning baseline, with a monotonic clock that
    /// only advances when a test advances it.
    Fixed,
}

impl ClockMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Fixed => "fixed",
        }
    }
}

impl std::str::FromStr for ClockMode {
    type Err = RuntimeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "system" => Ok(Self::System),
            "fixed" => Ok(Self::Fixed),
            other => Err(RuntimeError::Usage(format!(
                "unknown clock {other:?}; expected system or fixed"
            ))),
        }
    }
}

/// Determinism knobs.
///
/// `id_seed` makes the ID sequence reproducible; `clock` decides whether time
/// is real. Two processes sharing a runtime directory must use different ID
/// seeds — the same seed replays the same IDs, which the runtime detects and
/// refuses rather than writing over someone else's records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RuntimeOptions {
    pub id_seed: Option<u64>,
    pub clock: ClockMode,
    /// Trace file rotation limit. `None` keeps
    /// [`JsonlTraceSink::DEFAULT_MAX_BYTES`]; `Some(0)` disables rotation —
    /// tests that assert trace completeness over very long runs use it so
    /// retained generations cannot silently drop early events.
    pub trace_max_bytes: Option<u64>,
}

impl RuntimeOptions {
    /// Fully deterministic: fixed IDs and a pinned clock. The W4 fixture.
    pub const fn deterministic(seed: u64) -> Self {
        Self {
            id_seed: Some(seed),
            clock: ClockMode::Fixed,
            trace_max_bytes: None,
        }
    }

    /// Reproducible identities on a real clock — what a network call needs, so
    /// that latency and timeouts are measured rather than asserted.
    pub const fn deterministic_ids(seed: u64) -> Self {
        Self {
            id_seed: Some(seed),
            clock: ClockMode::System,
            trace_max_bytes: None,
        }
    }

    fn clocks(self) -> Clocks {
        match self.clock {
            ClockMode::System => Clocks::system(),
            ClockMode::Fixed => {
                let clock: Arc<FixedClock> = Arc::new(FixedClock::baseline());
                Clocks::new(
                    clock.clone() as Arc<dyn Clock>,
                    clock as Arc<dyn MonotonicClock>,
                )
            }
        }
    }

    fn ids(self) -> Arc<dyn IdGenerator> {
        match self.id_seed {
            Some(seed) => Arc::new(FixedIdGenerator::new(seed)),
            None => Arc::new(RandomIdGenerator),
        }
    }
}

/// Paths inside a runtime directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub dir: PathBuf,
}

impl RuntimePaths {
    pub const DB_FILE_NAME: &'static str = "kamimusuhi.sqlite";
    pub const WRITER_LOCK_FILE_NAME: &'static str = "writer.lock";

    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn database(&self) -> PathBuf {
        self.dir.join(Self::DB_FILE_NAME)
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join(RuntimeConfig::FILE_NAME)
    }

    pub fn trace(&self) -> PathBuf {
        self.dir.join(JsonlTraceSink::FILE_NAME)
    }

    /// The genome file. Absent on directories initialized before the genome
    /// layer existed; `open` then uses the default genome without writing.
    pub fn genome(&self) -> PathBuf {
        self.dir.join(Genome::FILE_NAME)
    }

    pub fn writer_lock(&self) -> PathBuf {
        self.dir.join(Self::WRITER_LOCK_FILE_NAME)
    }

    fn display(&self) -> String {
        self.dir.display().to_string()
    }
}

enum OpenMode {
    Operational { trace_max_bytes: Option<u64> },
    Snapshot,
}

/// An opened runtime: canonical store, configuration and trace, plus the
/// identity restored from disk.
pub struct Runtime {
    paths: RuntimePaths,
    config: RuntimeConfig,
    genome: Genome,
    kernel: RuntimeKernel,
    clocks: Clocks,
    ids: Arc<dyn IdGenerator>,
    trace: TraceRecorder,
    boot_id: BootId,
    individual: Individual,
    identity_context: serde_json::Value,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("dir", &self.paths.dir)
            .field("individual_id", &self.individual.individual_id)
            .field("boot_id", &self.boot_id)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Create a runtime directory and, only if the database holds no
    /// individual, one individual.
    ///
    /// An existing database is adopted, never re-initialized: if it holds an
    /// individual, that individual is the one this runtime has. If it cannot
    /// be restored, this fails — a corrupt runtime is a problem to fix, not a
    /// reason to become someone else.
    pub fn init(
        dir: impl AsRef<Path>,
        options: RuntimeOptions,
        general: crate::config::ResourceImplementation,
    ) -> Result<Self, RuntimeError> {
        Self::bootstrap(dir.as_ref(), options, general, None)
    }

    /// Seed a new local resident with its actual persona and routing
    /// declaration *before* the first identity manifest is enrolled. Never
    /// accept a change to an existing identity or reuse a canonical store.
    pub fn init_local_resident(
        dir: &Path,
        persona: crate::PersonaSetting,
        declarations: serde_json::Value,
    ) -> Result<Self, RuntimeError> {
        persona.check_privacy(kamimusuhi_core::routing::PrivacyConstraint::LocalOnly)?;
        if persona.backend != crate::PersonaBackendKind::Embedded {
            persona.build()?;
        }
        Self::bootstrap(
            dir,
            RuntimeOptions::default(),
            crate::ResourceImplementation::FakeA,
            Some((persona, declarations)),
        )
    }

    fn bootstrap(
        dir: &Path,
        options: RuntimeOptions,
        general: crate::config::ResourceImplementation,
        local: Option<(crate::PersonaSetting, serde_json::Value)>,
    ) -> Result<Self, RuntimeError> {
        let paths = RuntimePaths::new(dir);
        std::fs::create_dir_all(&paths.dir).map_err(|source| RuntimeError::DirectoryIo {
            path: paths.display(),
            message: source.to_string(),
        })?;
        if paths.config().exists() || (local.is_some() && paths.database().exists()) {
            return Err(RuntimeError::AlreadyInitialized {
                path: paths.display(),
            });
        }

        let trace_max_bytes = options.trace_max_bytes;
        let clocks = options.clocks();
        let ids = options.ids();
        let store = open_store(&paths, Arc::clone(&clocks.wall), Arc::clone(&ids))?;

        let node_id = NodeId::generate(ids.as_ref());
        let boot_id = BootId::generate(ids.as_ref());

        // Adopt an existing individual; create one only for an empty store.
        let existing = store.individuals()?;
        let newly_created = existing.is_empty();
        let individual = match existing.len() {
            0 => {
                let bootstrap = store.create_individual(NewIndividual {
                    individual_id: IndividualId::generate(ids.as_ref()),
                    root_commit_id: CommitId::generate(ids.as_ref()),
                    node_id,
                    boot_id,
                })?;
                bootstrap.individual
            }
            1 => existing[0],
            count => {
                return Err(RuntimeError::AmbiguousIndividual {
                    path: paths.display(),
                    count,
                });
            }
        };

        // Fails closed on a database that cannot account for its own head.
        store.load_head(individual.individual_id)?;

        let mut config = RuntimeConfig::new(node_id, general);
        let context = if let Some((persona, declarations)) = local {
            if !newly_created {
                return Err(RuntimeError::AlreadyInitialized {
                    path: paths.display(),
                });
            }
            config.persona = persona;
            // The first identity uses a single local generation endpoint.
            // No additional provider for preparation or assessment.
            config.decision = crate::config::DecisionSetting::RuleBased;
            Some(declarations)
        } else {
            None
        };
        config.save(&paths.config())?;
        // A fresh individual gets a neutral genome. It is infrastructure beside
        // the config, not canonical state: nothing in the store refers to it.
        let genome = Genome::new_default();
        genome.save(&paths.genome())?;

        let mut runtime = Self::assemble(
            paths,
            config,
            genome,
            store,
            clocks,
            ids,
            boot_id,
            individual,
            OpenMode::Operational { trace_max_bytes },
        )?;
        if let Some(context) = context {
            runtime.set_identity_context(context)?;
        }
        if newly_created {
            crate::identity_gate::Gate::enroll_new(
                &runtime.paths.dir,
                &runtime.identity_manifest()?,
            )?;
        }
        Ok(runtime)
    }

    /// Lightweight, non-migrating diagnostics. Unlike opening a runtime this
    /// creates no trace or writer epoch and never updates the identity gate.
    pub fn inspect_continuity(dir: &Path) -> Result<(Individual, ContinuityHead), RuntimeError> {
        let paths = RuntimePaths::new(dir);
        if paths.genome().exists() {
            Genome::load(&paths.genome())?;
        }
        Ok(SqliteStore::inspect_continuity(&paths.database())?)
    }

    /// Open an initialized runtime and restore its individual from disk.
    ///
    /// This does not claim the writer epoch, so it is safe for read-only
    /// commands. A command that intends to mutate calls
    /// [`Runtime::claim_writer`] explicitly.
    pub fn open(dir: impl AsRef<Path>, options: RuntimeOptions) -> Result<Self, RuntimeError> {
        let mode = OpenMode::Operational {
            trace_max_bytes: options.trace_max_bytes,
        };
        Self::open_existing(dir.as_ref(), options, mode)
    }

    /// Read a short report against a single current-schema SQLite snapshot.
    /// The callback cannot keep the runtime alive after the read. No migrations,
    /// new operational trace or writer epoch are created by opening the view.
    pub fn with_read_snapshot<T>(
        dir: &Path,
        report: impl FnOnce(&Self) -> T,
    ) -> Result<T, RuntimeError> {
        let runtime = Self::open_existing(dir, RuntimeOptions::default(), OpenMode::Snapshot)?;
        Ok(report(&runtime))
    }

    fn open_existing(
        dir: &Path,
        options: RuntimeOptions,
        mode: OpenMode,
    ) -> Result<Self, RuntimeError> {
        let paths = RuntimePaths::new(dir);
        if !paths.config().exists() || !paths.database().exists() {
            return Err(RuntimeError::NotInitialized {
                path: paths.display(),
            });
        }
        let config = RuntimeConfig::load(&paths.config())?;
        let genome = if paths.genome().exists() {
            Genome::load(&paths.genome())?
        } else {
            Genome::new_default()
        };
        let clocks = options.clocks();
        let ids = options.ids();
        let store = match mode {
            OpenMode::Operational { .. } => {
                open_store(&paths, Arc::clone(&clocks.wall), Arc::clone(&ids))?
            }
            OpenMode::Snapshot => SqliteStore::open_read_snapshot(&paths.database())?,
        };
        let existing = store.individuals()?;
        let individual = match existing.len() {
            0 => {
                // The one thing this runtime must never do is "recover" by
                // becoming a new individual.
                return Err(RuntimeError::NoIndividual {
                    path: paths.display(),
                });
            }
            1 => existing[0],
            count => {
                return Err(RuntimeError::AmbiguousIndividual {
                    path: paths.display(),
                    count,
                });
            }
        };
        store
            .load_head(individual.individual_id)
            .map_err(|_| RuntimeError::UnrestorableIndividual(individual.individual_id))?;

        let boot_id = BootId::generate(ids.as_ref());
        Self::assemble(
            paths, config, genome, store, clocks, ids, boot_id, individual, mode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        paths: RuntimePaths,
        config: RuntimeConfig,
        genome: Genome,
        store: SqliteStore,
        clocks: Clocks,
        ids: Arc<dyn IdGenerator>,
        boot_id: BootId,
        individual: Individual,
        mode: OpenMode,
    ) -> Result<Self, RuntimeError> {
        let sink = match mode {
            OpenMode::Snapshot => JsonlTraceSink::silent(paths.trace(), ids.as_ref()),
            OpenMode::Operational { trace_max_bytes } => JsonlTraceSink::open_with_limit(
                paths.trace(),
                ids.as_ref(),
                trace_max_bytes.unwrap_or(JsonlTraceSink::DEFAULT_MAX_BYTES),
            )
            .map_err(|source| RuntimeError::DirectoryIo {
                path: paths.trace().display().to_string(),
                message: source.to_string(),
            })?,
        };
        let trace = TraceRecorder::new(
            sink,
            Arc::clone(&clocks.wall),
            TraceCorrelation {
                individual_id: Some(individual.individual_id),
                node_id: Some(config.node_id),
                boot_id: Some(boot_id),
                process_id: Some(std::process::id()),
                ..TraceCorrelation::default()
            },
        );
        let kernel = ContinuityKernel::new(
            store,
            SelfMutationPolicyV1::default(),
            Arc::clone(&clocks.wall),
        );

        let identity_context = match std::env::var("KAMIMUSUHI_IDENTITY_DECLARATIONS") {
            Ok(value) if value.len() > 64 * 1024 => {
                return Err(
                    crate::identity_gate::GateError::Invalid("IDENTITY_CONTEXT_TOO_LARGE").into(),
                );
            }
            Ok(value) => serde_json::from_str(&value).map_err(|_| {
                crate::identity_gate::GateError::Invalid("IDENTITY_CONTEXT_INVALID")
            })?,
            Err(std::env::VarError::NotPresent) => serde_json::Value::Null,
            Err(_) => {
                return Err(
                    crate::identity_gate::GateError::Invalid("IDENTITY_CONTEXT_INVALID").into(),
                );
            }
        };
        let runtime = Self {
            identity_context,
            paths,
            config,
            genome,
            kernel,
            clocks,
            ids,
            trace,
            boot_id,
            individual,
        };
        runtime.trace.record_with(
            TraceEventKind::RuntimeBoot,
            TraceCorrelation::default(),
            serde_json::json!({
                "schema_version": runtime.schema_version(),
                "resources": runtime.config.resources,
                "genome_id": runtime.genome.genome_id,
                "genome_hash": runtime.genome.hash,
            }),
        );
        Ok(runtime)
    }

    pub fn identity_manifest(&self) -> Result<crate::identity_gate::Manifest, RuntimeError> {
        self.identity_manifest_for(&self.config, self.identity_context.clone())
    }

    pub fn identity_manifest_for(
        &self,
        config: &RuntimeConfig,
        context: serde_json::Value,
    ) -> Result<crate::identity_gate::Manifest, RuntimeError> {
        Ok(crate::identity_gate::Manifest::capture_with_declarations(
            config,
            crate::identity_gate::Binding {
                individual_id: self.individual.individual_id,
                root_commit_id: self.individual.root_commit_id,
            },
            context,
        )?)
    }

    pub fn identity_status(&self) -> Result<crate::identity_gate::GateStatus, RuntimeError> {
        let config = RuntimeConfig::load(&self.paths.config())?;
        let candidate = self.identity_manifest_for(&config, self.identity_context.clone())?;
        Ok(crate::identity_gate::Gate::status(
            &self.paths.dir,
            &candidate,
        )?)
    }

    /// Accept only the exact reviewed declaration; never replaces the individual.
    pub fn accept_identity(&self, review_token: &str) -> Result<(), RuntimeError> {
        let lease = self.identity_lease_file()?;
        lease
            .lock()
            .map_err(|_| crate::identity_gate::GateError::Storage)?;
        let _writer = self.lock_writer()?;
        let config = RuntimeConfig::load(&self.paths.config())?;
        let candidate = self.identity_manifest_for(&config, self.identity_context.clone())?;
        Ok(crate::identity_gate::Gate::accept(
            &self.paths.dir,
            &candidate,
            review_token,
        )?)
    }

    /// Both current disk declarations and the actual in-memory configuration
    /// must match the accepted revision. Read-only opening remains available.
    pub fn ensure_identity(&self) -> Result<(), RuntimeError> {
        let config = RuntimeConfig::load(&self.paths.config())?;
        let candidate = self.identity_manifest_for(&config, self.identity_context.clone())?;
        crate::identity_gate::Gate::ensure(&self.paths.dir, &candidate)?;
        crate::identity_gate::Gate::ensure(&self.paths.dir, &self.identity_manifest()?)?;
        Ok(())
    }

    pub fn set_identity_context(&mut self, context: serde_json::Value) -> Result<(), RuntimeError> {
        if serde_json::to_vec(&context)
            .map_err(|_| crate::identity_gate::GateError::Invalid("IDENTITY_CONTEXT_INVALID"))?
            .len()
            > 64 * 1024
        {
            return Err(
                crate::identity_gate::GateError::Invalid("IDENTITY_CONTEXT_TOO_LARGE").into(),
            );
        }
        self.identity_manifest_for(&self.config, context.clone())?
            .validate()?;
        self.identity_context = context;
        Ok(())
    }

    pub fn identity_context(&self) -> &serde_json::Value {
        &self.identity_context
    }

    fn identity_lease_file(&self) -> Result<std::fs::File, RuntimeError> {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.paths.dir.join("identity-use.lock"))
            .map_err(|_| crate::identity_gate::GateError::Storage.into())
    }

    /// A dispatch/reflection/commit lease. Acceptance takes the exclusive
    /// lease before the writer lock; normal model turns remain concurrent.
    pub fn lock_identity(&self) -> Result<std::fs::File, RuntimeError> {
        let lease = self.identity_lease_file()?;
        lease
            .lock_shared()
            .map_err(|_| crate::identity_gate::GateError::Storage)?;
        Ok(lease)
    }

    /// Operator maintenance must not resolve a turn that is still running.
    /// Use the same lease held across dispatch through durable writeback, but
    /// refuse contention instead of waiting and changing a reviewed snapshot.
    pub fn try_lock_identity_exclusive(&self) -> Result<std::fs::File, RuntimeError> {
        let lease = self.identity_lease_file()?;
        match lease.try_lock() {
            Ok(()) => Ok(lease),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(RuntimeError::Usage("MEMORY_WRITEBACK_BUSY".to_owned()))
            }
            Err(std::fs::TryLockError::Error(_)) => {
                Err(crate::identity_gate::GateError::Storage.into())
            }
        }
    }

    /// Take writer authority for this process, fencing out older epochs.
    ///
    /// This writes to the canonical store (a new epoch row and its audit
    /// event) but does not advance the continuity head. Read-only commands
    /// must not call it.
    pub fn claim_writer(&self) -> Result<WriterIdentity, RuntimeError> {
        Ok(self.kernel.store().claim_writer_epoch(
            self.individual.individual_id,
            self.config.node_id,
            self.boot_id,
        )?)
    }

    /// Gracefully release the held writer epoch (phase-3 W15 handoff).
    ///
    /// The released epoch is fenced from `activate` until a fresh claim
    /// advances the epoch, so a planned handover can never double-write.
    /// Fail-closed: an identity that does not match the current head epoch is
    /// refused.
    pub fn release_writer(&self, writer: WriterIdentity) -> Result<(), RuntimeError> {
        Ok(self
            .kernel
            .store()
            .release_writer_epoch(self.individual.individual_id, writer)?)
    }

    /// Export this runtime's canonical lineage for a rejoin (phase-3 W15).
    /// Payload-free: state record bodies never travel with the export.
    pub fn export_lineage(&self) -> Result<LineageExport, RuntimeError> {
        Ok(self
            .kernel
            .store()
            .export_lineage(self.individual.individual_id)?)
    }

    /// Adopt a remote lineage after a partition (phase-3 W15). Only a split
    /// or a strictly-ahead remote lineage is adoptable; anything else
    /// (identical, local-ahead, unrelated) fails closed with no change.
    pub fn adopt_lineage(&self, export: &LineageExport) -> Result<LineageAdoption, RuntimeError> {
        let individual_id = self.individual.individual_id;
        let local = self.kernel.store().commits(individual_id)?;
        match compare_lineage(&local, &export.commits) {
            LineageRelation::RemoteAhead { .. } | LineageRelation::Split(_) => {}
            other => {
                return Err(ContinuityError::from(LineageError::NotAdoptable {
                    relation: other.to_string(),
                })
                .into());
            }
        }
        Ok(self.kernel.store().adopt_lineage(export)?)
    }

    /// The stale-write quarantine: durably kept proposals that a fence or a
    /// stale predecessor refused, oldest first (phase-3 W15).
    pub fn quarantined_proposals(
        &self,
    ) -> Result<Vec<(MutationProposal, MutationDecision)>, RuntimeError> {
        Ok(self
            .kernel
            .store()
            .quarantined_proposals(self.individual.individual_id)?)
    }

    /// Hold the directory's writer lock until the returned file is dropped.
    ///
    /// Several processes may run turns against one directory at once; each
    /// claims its own epoch, which fences out the others. Claiming the epoch
    /// and submitting under it happen inside this lock so that a concurrent
    /// claim can never land between them. The lock is advisory (`flock`) and
    /// is released by the OS if the process dies.
    pub fn lock_writer(&self) -> Result<std::fs::File, RuntimeError> {
        let path = self.paths.writer_lock();
        let io = |e: std::io::Error| RuntimeError::DirectoryIo {
            path: path.display().to_string(),
            message: e.to_string(),
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io)?;
        file.lock().map_err(io)?;
        Ok(file)
    }

    pub fn store(&self) -> &SqliteStore {
        self.kernel.store()
    }

    pub const fn kernel(&self) -> &RuntimeKernel {
        &self.kernel
    }

    pub const fn paths(&self) -> &RuntimePaths {
        &self.paths
    }

    pub const fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    /// The heritable disposition this runtime runs with. Read-only here:
    /// a genome changes only through the `kamimusuhi-genome` CLI, never
    /// from inside a dialogue.
    pub const fn genome(&self) -> &Genome {
        &self.genome
    }

    /// Runtime settings derived from the genome.
    pub fn phenotype(&self) -> Phenotype {
        self.genome.phenotype()
    }

    /// Rewrite the configuration, e.g. to point a slot at another fake.
    /// Infrastructure only: nothing canonical changes.
    pub fn save_config(&mut self, config: RuntimeConfig) -> Result<(), RuntimeError> {
        config.save(&self.paths.config())?;
        self.config = config;
        Ok(())
    }

    pub const fn trace(&self) -> &TraceRecorder {
        &self.trace
    }

    pub fn set_trace_base(&mut self, base: TraceCorrelation) {
        self.trace.set_base(base);
    }

    pub const fn clocks(&self) -> &Clocks {
        &self.clocks
    }

    pub fn now(&self) -> kamimusuhi_core::time::UtcTimestamp {
        self.clocks.now_utc()
    }

    pub fn ids(&self) -> &Arc<dyn IdGenerator> {
        &self.ids
    }

    pub const fn boot_id(&self) -> BootId {
        self.boot_id
    }

    pub const fn individual(&self) -> Individual {
        self.individual
    }

    pub const fn individual_id(&self) -> IndividualId {
        self.individual.individual_id
    }

    pub fn head(&self) -> Result<ContinuityHead, RuntimeError> {
        Ok(self
            .kernel
            .store()
            .load_head(self.individual.individual_id)?)
    }

    pub fn schema_version(&self) -> SchemaVersion {
        self.kernel.store().schema_version()
    }

    pub fn stopping(&self) {
        self.trace
            .record(TraceEventKind::RuntimeStopping, TraceCorrelation::default());
    }
}

fn open_store(
    paths: &RuntimePaths,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
) -> Result<SqliteStore, RuntimeError> {
    Ok(SqliteStore::open(
        paths.database(),
        &StoreConfig::default(),
        clock,
        ids,
    )?)
}

#[cfg(test)]
mod tests {
    use kamimusuhi_core::continuity::Generation;

    use super::*;
    use crate::config::ResourceImplementation;

    fn options(seed: u64) -> RuntimeOptions {
        RuntimeOptions::deterministic(seed)
    }

    #[test]
    fn init_creates_one_individual_at_generation_zero() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let head = runtime.head().unwrap();
        assert_eq!(head.generation, Generation::ROOT);
        assert_eq!(head.individual_id, runtime.individual_id());
        assert!(runtime.paths().config().exists());
        assert!(runtime.paths().database().exists());
        assert!(runtime.paths().trace().exists());
    }

    #[test]
    fn read_snapshot_stays_consistent_across_another_writers_epoch_change() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Runtime::inspect_continuity(dir.path()).is_err());
        assert!(!RuntimePaths::new(dir.path()).database().exists());
        let runtime = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let initial = runtime.head().unwrap();
        let trace = std::fs::read(runtime.paths().trace()).unwrap();
        Runtime::with_read_snapshot(dir.path(), |snapshot| {
            assert!(snapshot.claim_writer().is_err());
            assert_eq!(snapshot.head().unwrap(), initial);
            runtime.claim_writer().unwrap();
            assert_ne!(runtime.head().unwrap().writer_epoch, initial.writer_epoch);
            assert_eq!(snapshot.head().unwrap(), initial);
            let report = crate::inspect::memory_report(snapshot, None, 1).unwrap();
            assert_eq!(report["activation_seq"], 0);
        })
        .unwrap();
        assert_eq!(std::fs::read(runtime.paths().trace()).unwrap(), trace);
        assert_eq!(
            Runtime::inspect_continuity(dir.path()).unwrap().1,
            runtime.head().unwrap()
        );
    }

    #[test]
    fn reopening_restores_the_same_individual_without_minting_one() {
        let dir = tempfile::tempdir().unwrap();
        let first = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let individual = first.individual_id();
        drop(first);

        let second = Runtime::open(dir.path(), options(2)).unwrap();
        assert_eq!(second.individual_id(), individual);
        assert_eq!(second.store().individuals().unwrap().len(), 1);
        // A fresh process lifetime, but the same individual.
        assert_eq!(
            second.store().individuals().unwrap()[0].individual_id,
            individual
        );
    }

    #[test]
    fn init_refuses_an_already_initialized_directory() {
        let dir = tempfile::tempdir().unwrap();
        Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        assert!(matches!(
            Runtime::init(dir.path(), options(2), ResourceImplementation::FakeA),
            Err(RuntimeError::AlreadyInitialized { .. })
        ));
    }

    #[test]
    fn opening_an_uninitialized_directory_does_not_create_an_individual() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Runtime::open(dir.path(), options(1)),
            Err(RuntimeError::NotInitialized { .. })
        ));
        assert!(!RuntimePaths::new(dir.path()).database().exists());
    }

    #[test]
    fn a_database_with_no_individual_is_refused_rather_than_repopulated() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let db = runtime.paths().database();
        drop(runtime);

        // Simulate a runtime whose identity is gone: the store is intact, the
        // individual is not. Recovering by minting a new one would silently
        // replace the individual, so it must fail instead.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DELETE FROM continuity_heads;
             DELETE FROM audit_events;
             DELETE FROM canonical_commits;
             DELETE FROM writer_epochs;
             DELETE FROM individuals;",
        )
        .unwrap();
        drop(conn);

        assert!(matches!(
            Runtime::open(dir.path(), options(2)),
            Err(RuntimeError::NoIndividual { .. })
        ));
    }

    #[test]
    fn an_individual_whose_head_is_gone_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let db = runtime.paths().database();
        let individual = runtime.individual_id();
        drop(runtime);

        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM continuity_heads;")
            .unwrap();
        drop(conn);

        match Runtime::open(dir.path(), options(2)) {
            Err(RuntimeError::UnrestorableIndividual(id)) => assert_eq!(id, individual),
            other => panic!("expected a fail-closed restore, got {other:?}"),
        }
    }

    #[test]
    fn claiming_the_writer_epoch_advances_the_epoch_but_not_the_head() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::init(dir.path(), options(1), ResourceImplementation::FakeA).unwrap();
        let before = runtime.head().unwrap();
        let writer = runtime.claim_writer().unwrap();
        let after = runtime.head().unwrap();
        assert!(writer.writer_epoch > before.writer_epoch);
        assert_eq!(after.commit_id, before.commit_id);
        assert_eq!(after.generation, before.generation);
    }
}

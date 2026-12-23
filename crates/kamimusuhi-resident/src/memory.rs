//! `GET|POST /v1/kamimusuhi/memory`: a read-only view of the individual's
//! memory for the operator dashboard.
//!
//! The resident keeps no store handle of its own — the same rule as dialogue:
//! it asks `kamimusuhi-runtime` for a read-only report against the runtime
//! directory, which opens the store without a writer epoch (SELECTs only).
//! The bundled runtime is asked in-process; a fixture or wrapper still runs
//! as a bounded child. Answers are cached briefly so a polling dashboard
//! cannot open a store per request.

use std::path::Path;
use std::time::{Duration, Instant};

use kamimusuhi_runtime::Runtime;
use serde_json::{Value, json};

use crate::state::Shared;
use crate::util::CommandOutput;

/// How long one report may be reused. Dashboards poll every 10-30s; this
/// bounds the report rate to roughly once per two polls per viewer.
const CACHE_TTL: Duration = Duration::from_secs(20);
/// A wedged store open must not pin an HTTP thread.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(45);

/// Scope each cached answer to one resident. An in-flight read that started
/// before a dialogue turn finished must not repopulate the invalidated slot.
#[derive(Default)]
pub(crate) struct ReportCache {
    version: u64,
    last: Option<(String, Instant, Value)>,
}

impl ReportCache {
    pub(crate) fn invalidate(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.last = None;
    }
}

/// Why a read-only runtime report produced no value.
pub(crate) enum ReportFailure {
    /// The deadline passed before anything produced a report.
    TimedOut,
    /// Failed to open or query the read-only snapshot. Do not fall back
    /// to a writable runtime on errors such as an incompatible schema.
    Snapshot,
    /// A child ran but produced no report; the caller classifies why.
    Child(CommandOutput),
}

/// Read one read-only runtime report. The bundled runtime is asked in-process;
/// a fixture or wrapper runs as a bounded child, exactly as before.
pub(crate) fn read_report(
    binary: &Path,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: Option<usize>,
    report: impl FnOnce(&Runtime) -> Option<Value> + Send + 'static,
) -> Result<Value, ReportFailure> {
    // Any name but the bundled runtime is a fixture or wrapper and keeps its
    // subprocess contract.
    if binary
        .file_stem()
        .is_some_and(|name| name == "kamimusuhi-runtime")
    {
        let dir = dir.to_path_buf();
        let in_process = crate::util::call_with_timeout(timeout, move || {
            Runtime::with_read_snapshot(&dir, report).ok().flatten()
        });
        return in_process
            .ok_or(ReportFailure::TimedOut)?
            .ok_or(ReportFailure::Snapshot);
    }
    let Some(output) =
        crate::util::run_with_timeout_env(&binary.to_string_lossy(), args, &[], timeout)
    else {
        return Err(ReportFailure::TimedOut);
    };
    if !output.success || max_bytes.is_some_and(|max| output.stdout.len() > max) {
        return Err(ReportFailure::Child(output));
    }
    serde_json::from_str(&output.stdout)
        .ok()
        .or_else(|| {
            output
                .stdout
                .lines()
                .rev()
                .find_map(|line| serde_json::from_str(line).ok())
        })
        .ok_or(ReportFailure::Child(output))
}

/// Returns (HTTP status, body).
pub fn memory(shared: &Shared, request: &Value) -> (u16, Value) {
    let Some(config) = &shared.config.dialogue else {
        return (
            404,
            json!({"error": "memory is served by the continuity node"}),
        );
    };
    if !request.is_object() || request.get("subject").is_some_and(|s| !s.is_string()) {
        return (400, json!({"error": "subject must be text"}));
    }
    let subject = request["subject"].as_str().map(str::to_owned);
    if let Some(subject) = subject.as_deref()
        && !crate::dialogue::valid_subject(subject)
    {
        return (400, json!({"error": crate::dialogue::SUBJECT_ERROR}));
    }
    let limit =
        usize::try_from(request["limit"].as_u64().unwrap_or(24).clamp(1, 200)).unwrap_or(24);
    if !config.dir.join("kamimusuhi.sqlite").is_file() {
        return (
            503,
            json!({"error": "individual is not initialized on this node"}),
        );
    }
    let key = format!("{}\x1f{limit}", subject.as_deref().unwrap_or(""));
    let version = {
        let cache = shared
            .memory_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some((cached_key, at, body)) = cache.last.as_ref()
            && *cached_key == key
            && at.elapsed() < CACHE_TTL
        {
            return (200, body.clone());
        }
        cache.version
    };
    let dir = config.dir.to_string_lossy().into_owned();
    let limit_arg = limit.to_string();
    let mut args = vec![
        "memory",
        "--dir",
        dir.as_str(),
        "--limit",
        limit_arg.as_str(),
    ];
    if let Some(subject) = subject.as_deref() {
        args.push("--subject");
        args.push(subject);
    }
    let in_process_subject = subject.clone();
    let mut report = match read_report(
        &config.runtime_binary,
        &config.dir,
        &args,
        SPAWN_TIMEOUT,
        None,
        move |runtime| {
            kamimusuhi_runtime::inspect::memory_report(
                runtime,
                in_process_subject.as_deref(),
                limit,
            )
            .ok()
        },
    ) {
        Ok(report) => report,
        Err(ReportFailure::TimedOut) => {
            return (
                504,
                json!({"error": "memory report timed out or could not start"}),
            );
        }
        Err(ReportFailure::Snapshot | ReportFailure::Child(_)) => {
            return (502, json!({"error": "memory report failed"}));
        }
    };
    report["cached_for_secs"] = json!(CACHE_TTL.as_secs());
    let mut cache = shared
        .memory_cache
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if cache.version == version {
        cache.last = Some((key, Instant::now(), report.clone()));
    }
    (200, report)
}

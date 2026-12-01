//! Process self-metrics for `/status`: RSS and average CPU, plus structured
//! classification of the failures the resident can observe about itself.
//!
//! Linux reads `/proc`; other platforms report `null` fields rather than
//! failing. This is observability for the Pi's `RAM < 300MB / CPU < 5%`
//! idle budget — cheap, lock-free, and absent elsewhere.

use kamimusuhi_core::self_diagnose::{Diagnosis, FailureTelemetry, SafeRepairAction};
use serde_json::{Value, json};

/// Parse `VmRSS` from `/proc/self/status` content. Returns kibibytes.
#[cfg(any(target_os = "linux", test))]
fn rss_kib(status: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

/// Parse `utime + stime` jiffies from `/proc/self/stat` content.
/// The comm field is parenthesized and may contain spaces, so fields are
/// counted from the last `)`.
#[cfg(any(target_os = "linux", test))]
fn cpu_jiffies(stat: &str) -> Option<u64> {
    let rest = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After comm: fields[0]=state, so utime is index 11, stime index 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

/// `{"rss_bytes", "cpu_seconds", "cpu_pct_avg"}` — `cpu_pct_avg` is CPU
/// over the process's measured lifetime, not instantaneous load.
pub fn read() -> Value {
    self_metrics()
}

/// Classify one component failure into the conservative autonomy contract.
///
/// This is the single classification entry point self-monitoring uses. The
/// result either names a repair that cannot make the failure worse, or it
/// requires an operator. Credential renewal, foreign-port takeover and memory
/// pressure are deliberately never converted into automatic repairs.
#[must_use]
pub fn diagnose(
    component: &str,
    exit_code: Option<i32>,
    stderr: &str,
    log_tail: &str,
) -> Diagnosis {
    FailureTelemetry {
        component: component.to_owned(),
        exit_code,
        stderr: stderr.to_owned(),
        log_tail: log_tail.to_owned(),
    }
    .diagnose()
}

struct ObservedFailure {
    source: String,
    telemetry: FailureTelemetry,
}

fn field(entry: &Value, key: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Collect the failed components already visible in a status document.
///
/// Only an explicit failure counts: an unmeasured tier or peer is unknown, not
/// down. The evidence is passed to the core classifier unchanged; this module
/// never widens what may be auto-repaired.
fn observed_failures(status: &Value) -> Vec<ObservedFailure> {
    let mut observed = Vec::new();

    if let Some(tiers) = status["routing"]["tiers"].as_object() {
        for (name, tier) in tiers {
            if tier.get("healthy").and_then(Value::as_bool) != Some(false) {
                continue;
            }
            let error = field(tier, "error");
            let unmeasured = error.is_empty()
                && tier.get("checked_at").is_none_or(Value::is_null)
                && tier.get("last_ok").is_none_or(Value::is_null);
            if unmeasured {
                continue;
            }
            observed.push(ObservedFailure {
                source: format!("tier:{name}"),
                telemetry: FailureTelemetry {
                    component: "provider".to_owned(),
                    exit_code: None,
                    stderr: error,
                    log_tail: field(tier, "status"),
                },
            });
        }
    }

    if let Some(peers) = status["peers"].as_object() {
        for (id, peer) in peers {
            if peer.get("healthy").and_then(Value::as_bool) != Some(false) {
                continue;
            }
            let error = field(peer, "error");
            let unmeasured = error.is_empty()
                && peer.get("checked_at").is_none_or(Value::is_null)
                && peer.get("last_ok").is_none_or(Value::is_null);
            if unmeasured {
                continue;
            }
            observed.push(ObservedFailure {
                source: format!("peer:{id}"),
                telemetry: FailureTelemetry {
                    component: "peer".to_owned(),
                    exit_code: None,
                    stderr: error,
                    log_tail: String::new(),
                },
            });
        }
    }

    let nas = &status["nas"];
    if nas.get("configured").and_then(Value::as_bool) == Some(true)
        && nas
            .get("probe")
            .and_then(|probe| probe.get("healthy"))
            .and_then(Value::as_bool)
            != Some(true)
    {
        let error = field(&nas["probe"], "error");
        observed.push(ObservedFailure {
            source: "nas".to_owned(),
            telemetry: FailureTelemetry {
                component: "nas".to_owned(),
                exit_code: None,
                stderr: if error.is_empty() {
                    "NAS not mounted".to_owned()
                } else {
                    error
                },
                log_tail: field(nas, "root"),
            },
        });
    }

    if let Some(servers) = status["mcp"].as_array() {
        for server in servers {
            if server.get("state").and_then(Value::as_str) == Some("running") {
                continue;
            }
            observed.push(ObservedFailure {
                source: format!("mcp:{}", field(server, "name")),
                telemetry: FailureTelemetry {
                    component: "mcp".to_owned(),
                    exit_code: None,
                    stderr: field(server, "error"),
                    log_tail: field(server, "state"),
                },
            });
        }
    }

    if let Some(jobs) = status["jobs"].as_object() {
        for (name, job) in jobs {
            if job.get("ok").and_then(Value::as_bool) != Some(false) {
                continue;
            }
            let tail = job["stderr_tail"]
                .as_array()
                .and_then(|lines| lines.last())
                .and_then(Value::as_str)
                .unwrap_or("");
            observed.push(ObservedFailure {
                source: format!("job:{name}"),
                telemetry: FailureTelemetry {
                    component: format!("job:{name}"),
                    exit_code: job
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .and_then(|code| i32::try_from(code).ok()),
                    stderr: field(job, "error"),
                    log_tail: tail.to_owned(),
                },
            });
        }
    }

    observed
}

/// Structured diagnoses for every failed component in a status document.
///
/// `requires_operator == true` entries always have `safe_auto_repair == None`;
/// that separation is the contract, not a convention at the call site.
#[must_use]
pub fn diagnose_anomalies(status: &Value) -> Vec<Diagnosis> {
    observed_failures(status)
        .into_iter()
        .map(|failure| failure.telemetry.diagnose())
        .collect()
}

/// JSON view of the anomalies for `/status`: source, classification and the
/// one permitted response. Operator-only incidents are shown without a repair.
#[must_use]
pub fn health(status: &Value) -> Value {
    let anomalies: Vec<Value> = observed_failures(status)
        .into_iter()
        .map(|failure| {
            let diagnosis = failure.telemetry.diagnose();
            json!({
                "source": failure.source,
                "kind": diagnosis.kind.as_str(),
                "safe_auto_repair": diagnosis.safe_auto_repair.map(SafeRepairAction::as_str),
                "requires_operator": diagnosis.requires_operator,
                "summary": diagnosis.summary,
            })
        })
        .collect();
    let operator_required = anomalies
        .iter()
        .filter(|entry| entry["requires_operator"].as_bool() == Some(true))
        .count();
    let safe_auto_repairs = anomalies
        .iter()
        .filter(|entry| entry["safe_auto_repair"].is_string())
        .count();
    json!({
        "anomalies": anomalies,
        "operator_required": operator_required,
        "safe_auto_repairs": safe_auto_repairs,
    })
}

#[cfg(target_os = "linux")]
fn self_metrics() -> Value {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let elapsed = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64();
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rss = rss_kib(&status).map(|k| k * 1024);
    // Linux clock tick is almost universally 100Hz; a lifetime-average
    // figure for a health document does not need sysconf precision.
    let hz = 100.0;
    let cpu_seconds = cpu_jiffies(&stat).map(|j| j as f64 / hz);
    let cpu_pct = cpu_seconds.map(|s| {
        if elapsed < 1.0 {
            0.0
        } else {
            s / elapsed * 100.0
        }
    });
    json!({
        "rss_bytes": rss,
        "cpu_seconds": cpu_seconds,
        "cpu_pct_avg": cpu_pct,
    })
}

#[cfg(not(target_os = "linux"))]
fn self_metrics() -> Value {
    json!({"rss_bytes": null, "cpu_seconds": null, "cpu_pct_avg": null})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_status() {
        let status = "Name:\tkamimusuhi\nVmRSS:\t   12345 kB\nVmSize:\t999 kB\n";
        assert_eq!(rss_kib(status), Some(12345));
        assert_eq!(rss_kib("Name:\tx"), None);
    }

    #[test]
    fn parses_proc_stat_with_spaced_comm() {
        // utime=100, stime=50 (fields 14,15; after comm close: idx 11,12).
        let stat = "123 (weird name) S 1 2 3 4 5 6 7 8 9 10 100 50 0 0 20";
        assert_eq!(cpu_jiffies(stat), Some(150));
    }

    #[test]
    fn selfmon_keeps_operator_only_failures_unrepaired() {
        use kamimusuhi_core::self_diagnose::FailureKind;

        let auth = diagnose("provider", None, "HTTP 401 Unauthorized", "");
        assert_eq!(auth.kind, FailureKind::ProviderAuthExpired);
        assert!(auth.requires_operator);
        assert_eq!(auth.safe_auto_repair, None);

        let port = diagnose("server", Some(1), "bind: address already in use", "");
        assert_eq!(port.kind, FailureKind::PortInUseByOther);
        assert!(port.requires_operator);
        assert_eq!(port.safe_auto_repair, None);

        let oom = diagnose("runtime", Some(137), "", "");
        assert_eq!(oom.kind, FailureKind::OutOfMemory);
        assert!(oom.requires_operator);
        assert_eq!(oom.safe_auto_repair, None);

        let unknown = diagnose("mystery", None, "something odd happened", "");
        assert_eq!(unknown.kind, FailureKind::Unknown);
        assert!(unknown.requires_operator);
        assert_eq!(unknown.safe_auto_repair, None);
    }
}

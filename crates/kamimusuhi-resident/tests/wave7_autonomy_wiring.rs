//! Wave 7: the resident body reports itself.
//!
//! `status` derives a Wave 5 interoception snapshot from the operational
//! signals the resident already publishes and attaches the regulator decision
//! without rewriting the document. `selfmon` turns observed component failures
//! into structured diagnoses, keeping operator-only incidents out of the safe
//! auto-repair lane.

use kamimusuhi_core::self_diagnose::{FailureKind, SafeRepairAction};
use kamimusuhi_resident::selfmon::{diagnose, diagnose_anomalies, health};
use kamimusuhi_resident::status::{
    INTEROCEPTION_KEY, attach_interoception, interoception, interoception_snapshot, render,
};
use serde_json::{Value, json};

fn healthy_status() -> Value {
    json!({
        "node": {"node": "pi", "role": "continuity"},
        "routing": {
            "order": ["local", "hai"],
            "active_primary": "local",
            "tiers": {
                "local": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z", "error": null},
                "hai": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z", "error": null},
            },
            "completions": {
                "local": {"status": "answered", "observations": 20, "failures": 0},
            },
            "cost_guard": {"session_usd": 0.0, "session_remaining_usd": 10.0},
            "usage": {"persistence_healthy": true},
        },
        "peers": {
            "mac": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z", "error": null},
        },
        "nas": {
            "configured": true,
            "root": "/mnt/nas",
            "probe": {"healthy": true},
            "spool_backlog_files": 0,
            "spool_backlog_bytes": 0,
            "spool_warn": false,
        },
        "hai_account": {"detail": {"balance_jpy": 5000.0, "low_balance": false}},
        "memory_stall": {"state": "ok", "reason": "BELOW_THRESHOLD"},
        "generated_at": "2026-12-01T00:00:00Z",
    })
}

fn degraded_status() -> Value {
    json!({
        "node": {"node": "pi", "role": "continuity"},
        "routing": {
            "order": ["local", "hai"],
            "active_primary": null,
            "tiers": {
                "local": {
                    "healthy": false,
                    "checked_at": "2026-12-01T00:00:00Z",
                    "error": "connection refused",
                },
                "hai": {
                    "healthy": false,
                    "checked_at": "2026-12-01T00:00:00Z",
                    "error": "HTTP 401 Unauthorized",
                },
            },
            "completions": {
                "local": {"status": "failed", "observations": 10, "failures": 9},
            },
            "cost_guard": {"session_usd": 9.9, "session_remaining_usd": 0.1},
            "usage": {"persistence_healthy": false},
        },
        "peers": {
            "mac": {
                "healthy": false,
                "last_ok": "2026-11-30T00:00:00Z",
                "error": "probe timeout",
            },
        },
        "nas": {
            "configured": true,
            "root": "/mnt/nas",
            "probe": {"healthy": false, "error": "not mounted"},
            "spool_backlog_files": 900,
            "spool_backlog_bytes": 104_857_600,
            "spool_warn": true,
        },
        "hai_account": {"detail": {"balance_jpy": 100.0, "low_balance": true}},
        "memory_stall": {"state": "stalled", "reason": "STALLED_NO_REFLECTION"},
        "generated_at": "2026-12-01T00:00:00Z",
    })
}

fn actions(status: &Value) -> Vec<String> {
    status[INTEROCEPTION_KEY]["maintenance_actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

fn reasons(status: &Value) -> Vec<String> {
    status[INTEROCEPTION_KEY]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn healthy_status_reports_a_quiet_body() {
    let status = healthy_status();
    let snapshot = interoception_snapshot(&status);
    assert_eq!(snapshot.compute_pressure, 0.0);
    assert_eq!(snapshot.memory_integrity, 1.0);
    assert_eq!(snapshot.prediction_error, 0.0);
    assert_eq!(snapshot.consolidation_debt, 0.0);
    assert_eq!(snapshot.budget_headroom, 1.0);
    assert_eq!(snapshot.connectivity_health, 1.0);
    assert!(snapshot.is_valid());

    let block = interoception(&status);
    assert_eq!(block["sleep_pressure_high"], false);
    assert_eq!(block["degrade_to_reflex"], false);
    assert_eq!(block["salience_threshold"], 0.5);
    assert_eq!(block["maintenance_actions"], json!([]));
    assert_eq!(block["reasons"], json!(["salience_threshold_adjusted"]));
}

#[test]
fn degraded_status_raises_sleep_and_reflex_with_explained_actions() {
    let mut status = degraded_status();
    attach_interoception(&mut status);
    let snapshot = interoception_snapshot(&status);
    assert_eq!(snapshot.compute_pressure, 1.0);
    assert_eq!(snapshot.prediction_error, 0.9);
    assert_eq!(snapshot.memory_integrity, 0.05);
    assert_eq!(snapshot.consolidation_debt, 0.9);
    assert!(snapshot.budget_headroom <= 0.2);
    assert_eq!(snapshot.connectivity_health, 0.0);
    assert!(snapshot.is_valid());

    let block = interoception(&status);
    assert_eq!(block["sleep_pressure_high"], true);
    assert_eq!(block["degrade_to_reflex"], true);
    assert!(block["salience_threshold"].as_f64().unwrap() > 0.5);

    let actions = actions(&status);
    for expected in [
        "schedule_consolidation",
        "defer_non_essential_work",
        "reduce_workspace_load",
        "enter_rest_cycle",
        "verify_connectivity",
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "missing {expected} in {actions:?}"
        );
    }
    // No privacy boundary is tightened from signals the resident does not own.
    assert!(!actions.iter().any(|a| a == "tighten_privacy_boundary"));

    let reasons = reasons(&status);
    for expected in [
        "compute_pressure_high",
        "consolidation_debt_high",
        "memory_integrity_low",
        "budget_headroom_low",
        "connectivity_health_low",
        "prediction_error_high",
        "sleep_pressure_high",
        "reflex_degradation_required",
        "salience_threshold_adjusted",
    ] {
        assert!(
            reasons.iter().any(|reason| reason == expected),
            "missing {expected} in {reasons:?}"
        );
    }
    // A high salience threshold is not a reason to hide degradation.
    assert!(
        block["reasons"]
            .to_string()
            .contains("reflex_degradation_required")
    );
}

#[test]
fn attachment_is_non_destructive_and_does_not_change_the_exit_code() {
    let mut status = degraded_status();
    let before = status.clone();
    let (_, ok_before) = render(&before);

    assert!(attach_interoception(&mut status));
    assert_eq!(status["node"], before["node"]);
    assert_eq!(status["routing"], before["routing"]);
    assert_eq!(status["peers"], before["peers"]);
    assert_eq!(status["nas"], before["nas"]);
    assert_eq!(status["memory_stall"], before["memory_stall"]);
    assert_eq!(status["generated_at"], before["generated_at"]);
    assert!(status[INTEROCEPTION_KEY].is_object());

    let (text, ok_after) = render(&status);
    assert_eq!(ok_after, ok_before);
    assert!(text.contains("INTEROCEPTION"));
    assert!(text.contains("sleep=true"));
    assert!(text.contains("reflex=true"));

    // A non-object document is left untouched rather than corrupted.
    let mut scalar = json!("not-a-status-document");
    assert!(!attach_interoception(&mut scalar));
    assert_eq!(scalar, json!("not-a-status-document"));
}

#[test]
fn selfmon_never_auto_repairs_operator_incidents() {
    for (component, exit_code, stderr) in [
        ("provider", None, "HTTP 401 Unauthorized"),
        ("provider", None, "token expired"),
        ("provider", None, "403 forbidden"),
        ("server", Some(1), "bind: address already in use"),
        ("server", Some(1), "EADDRINUSE"),
        ("runtime", Some(137), ""),
        ("runtime", None, "the system is out of memory"),
        ("mystery", None, "an unrecognised failure"),
    ] {
        let diagnosis = diagnose(component, exit_code, stderr, "");
        assert!(
            diagnosis.requires_operator,
            "{component}/{stderr} must require an operator"
        );
        assert_eq!(
            diagnosis.safe_auto_repair, None,
            "{component}/{stderr} must not be auto-repaired"
        );
    }

    assert_eq!(
        diagnose("provider", None, "HTTP 401 Unauthorized", "").kind,
        FailureKind::ProviderAuthExpired
    );
    assert_eq!(
        diagnose("server", Some(1), "bind: address already in use", "").kind,
        FailureKind::PortInUseByOther
    );
}

#[test]
fn selfmon_maps_safe_repairs_to_the_observed_failure() {
    for (component, stderr, kind, repair) in [
        (
            "sqlite",
            "database is locked (SQLITE_BUSY)",
            FailureKind::SqliteLockOrWal,
            SafeRepairAction::WalCheckpoint,
        ),
        (
            "sqlite",
            "WAL checkpoint failed",
            FailureKind::SqliteLockOrWal,
            SafeRepairAction::WalCheckpoint,
        ),
        (
            "cache",
            "derived cache corrupt: invalid header",
            FailureKind::CorruptDerivedCache,
            SafeRepairAction::RebuildDerivedCache,
        ),
        (
            "mcp",
            "mcp server crashed: connection closed",
            FailureKind::McpProcessCrash,
            SafeRepairAction::RestartMcpServer,
        ),
        (
            "nas",
            "mount point unavailable: not mounted",
            FailureKind::NasUnmounted,
            SafeRepairAction::SpoolToLocalDisk,
        ),
        (
            "provider",
            "429 too many requests",
            FailureKind::ProviderRateLimited,
            SafeRepairAction::FallbackProviderTier,
        ),
    ] {
        let diagnosis = diagnose(component, None, stderr, "");
        assert_eq!(diagnosis.kind, kind, "{component}/{stderr}");
        assert_eq!(
            diagnosis.safe_auto_repair,
            Some(repair),
            "{component}/{stderr}"
        );
        assert!(!diagnosis.requires_operator, "{component}/{stderr}");
    }
}

#[test]
fn selfmon_diagnoses_status_anomalies_with_expected_repairs() {
    let status = json!({
        "routing": {
            "tiers": {
                "local": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z"},
                "hai": {
                    "healthy": false,
                    "checked_at": "2026-12-01T00:00:00Z",
                    "error": "HTTP 401 Unauthorized",
                },
            },
        },
        "peers": {},
        "nas": {
            "configured": true,
            "root": "/mnt/nas",
            "probe": {"healthy": false, "error": "not mounted"},
        },
        "mcp": [
            {"name": "files", "state": "running", "tools": 3},
            {
                "name": "coder",
                "state": "crashed",
                "error": "mcp process exited unexpectedly",
            },
        ],
        "jobs": {
            "backup": {
                "ok": false,
                "error": "database is locked",
                "stderr_tail": ["SQLITE_BUSY"],
            },
        },
    });

    let diagnoses = diagnose_anomalies(&status);
    let kinds: Vec<FailureKind> = diagnoses.iter().map(|diagnosis| diagnosis.kind).collect();
    assert_eq!(diagnoses.len(), 4);
    assert!(kinds.contains(&FailureKind::ProviderAuthExpired));
    assert!(kinds.contains(&FailureKind::NasUnmounted));
    assert!(kinds.contains(&FailureKind::McpProcessCrash));
    assert!(kinds.contains(&FailureKind::SqliteLockOrWal));

    for diagnosis in &diagnoses {
        if diagnosis.requires_operator {
            assert_eq!(diagnosis.safe_auto_repair, None);
        } else {
            assert!(diagnosis.safe_auto_repair.is_some());
        }
    }

    let view = health(&status);
    assert_eq!(view["operator_required"], 1);
    assert_eq!(view["safe_auto_repairs"], 3);
    assert_eq!(view["anomalies"].as_array().unwrap().len(), 4);
    let auth = view["anomalies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "provider_auth_expired")
        .unwrap();
    assert_eq!(auth["requires_operator"], true);
    assert_eq!(auth["safe_auto_repair"], Value::Null);
}

#[test]
fn selfmon_ignores_unmeasured_and_healthy_components() {
    let status = json!({
        "routing": {
            "tiers": {
                "unprobed": {"healthy": false, "checked_at": null, "last_ok": null},
            },
        },
        "peers": {
            "mac": {"healthy": true, "checked_at": "2026-12-01T00:00:00Z"},
            "silent": {"healthy": false, "checked_at": null, "last_ok": null},
        },
        "nas": {"configured": false, "probe": {"healthy": false, "error": "not mounted"}},
        "mcp": [{"name": "files", "state": "running"}],
        "jobs": {"sync": {"ok": true}},
    });
    assert!(diagnose_anomalies(&status).is_empty());
    assert_eq!(health(&status)["operator_required"], 0);
}

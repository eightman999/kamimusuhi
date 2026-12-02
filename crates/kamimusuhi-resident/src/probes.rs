//! Background loops: health probes, spool→NAS sync, heartbeat and snapshots.
//!
//! Each loop owns one thread. A loop that blocks (a hung NFS mount, a peer
//! that accepts TCP but never answers) delays only itself.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kamimusuhi_resource_http::{Endpoint, Header, HttpError, TrustAnchors, http};
use serde_json::{Value, json};

use crate::config::{NodeRole, TierConfig};
use crate::state::Shared;
use crate::util::{
    atomic_write, call_with_timeout, file_stamp, iso8601, run_with_timeout, unix_now,
};

pub const ROUTE_HEADER: &str = "X-Kamimusuhi-Route";

/// Resolve a credential by environment variable name. Never logs the value.
pub fn bearer(auth_env: Option<&str>) -> Result<Vec<Header>, String> {
    let Some(name) = auth_env else {
        return Ok(Vec::new());
    };
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(vec![Header {
            name: "Authorization".to_owned(),
            value: format!("Bearer {}", value.trim()),
        }]),
        _ => Err(format!("credential env {name} is not set")),
    }
}

pub fn describe(error: &HttpError) -> String {
    match error {
        HttpError::InvalidRequest(m) => format!("invalid request: {m}"),
        HttpError::Timeout { elapsed_ms, phase } => {
            format!("timeout in {phase} after {elapsed_ms}ms")
        }
        HttpError::Transport(m) => format!("transport: {m}"),
        HttpError::Malformed(m) => format!("malformed response: {m}"),
        HttpError::Tls { kind, detail } => format!("tls {kind}: {detail}"),
    }
}

/// GET `base + suffix` and parse JSON. Non-2xx is an error.
pub fn get_json(
    base: &str,
    suffix: &str,
    headers: &[Header],
    timeout: Duration,
) -> Result<Value, String> {
    let endpoint = Endpoint::parse(base, suffix)?;
    let response = http::get_json(&endpoint, headers, timeout, &TrustAnchors::Webpki)
        .map_err(|e| describe(&e))?;
    if !response.is_success() {
        return Err(format!("HTTP {}", response.status));
    }
    serde_json::from_str(&response.body).map_err(|_| "response is not JSON".to_owned())
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let started = Instant::now();
    let value = f();
    (
        value,
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    )
}

fn every(name: &str, period: Duration, mut tick: impl FnMut() + Send + 'static) {
    let _ = thread::Builder::new().name(name.to_owned()).spawn(move || {
        loop {
            let started = Instant::now();
            tick();
            thread::sleep(
                period
                    .saturating_sub(started.elapsed())
                    .max(Duration::from_secs(1)),
            );
        }
    });
}

pub fn probe_tier(tier: &TierConfig) -> Result<Value, String> {
    let mut headers = bearer(tier.auth_env.as_deref())?;
    if tier.peer_local_only {
        headers.push(Header {
            name: ROUTE_HEADER.to_owned(),
            value: "local".to_owned(),
        });
    }
    let models = get_json(&tier.base_url, "/models", &headers, Duration::from_secs(6))?;
    let catalog = models
        .get("data")
        .and_then(Value::as_array)
        .ok_or("backend returned no model catalog")?;
    let mut has_model = false;
    for entry in catalog {
        let id = entry["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or("backend returned an invalid model catalog")?;
        has_model |= id == tier.model;
    }
    Ok(json!({"models": catalog.len(), "configured_model_listed": has_model}))
}

/// Grace window after the first healthy response to let a faster route
/// (e.g. LAN/Tailscale alongside a Cloudflare Tunnel) finish and win.
const FASTEST_ROUTE_GRACE: Duration = Duration::from_millis(150);

/// Probe one peer across all configured addresses (`url` + `alt_urls`) in
/// parallel and remember whichever healthy address answered fastest.
///
/// Once the first healthy address answers, we wait up to [`FASTEST_ROUTE_GRACE`]
/// (or until all candidates report) so an unreachable auxiliary route (e.g. LAN
/// when away from home) never stalls failover to `https://mio.furinlab.com`.
pub fn probe_peer(s: &Shared, peer: &crate::config::PeerConfig) {
    let mut urls: Vec<String> = Vec::new();
    for u in peer.urls() {
        if !urls.iter().any(|existing| existing == u) {
            urls.push(u.to_owned());
        }
    }
    let headers = crate::client::cf_access_headers();
    if urls.len() <= 1 {
        let mut answered = None;
        let (outcome, ms) = timed(|| {
            let Some(url) = urls.first() else {
                return Err("no address".to_owned());
            };
            let mut res = get_json(url, "/health", &headers, Duration::from_secs(5));
            if let Ok(v) = &mut res {
                answered = Some(url.clone());
                v["reached_via"] = serde_json::json!(url);
            }
            res
        });
        if let Some(url) = answered {
            s.peer_urls
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .insert(peer.id.clone(), url);
        }
        s.peers
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .entry(peer.id.clone())
            .or_default()
            .record(outcome, ms);
        return;
    }

    let (tx, rx) = std::sync::mpsc::channel::<(String, Result<Value, String>, u64)>();
    for url in &urls {
        let tx = tx.clone();
        let url = url.clone();
        let headers = headers.clone();
        let _ = thread::Builder::new()
            .name(format!("probe-peer-{}", peer.id))
            .spawn(move || {
                let (res, ms) =
                    timed(|| get_json(&url, "/health", &headers, Duration::from_secs(4)));
                let _ = tx.send((url, res, ms));
            });
    }
    drop(tx);

    let total = urls.len();
    let mut best: Option<(String, Value, u64)> = None;
    let mut candidates = Vec::new();
    let mut last_err = "no address".to_owned();
    let mut grace_deadline: Option<Instant> = None;

    for _ in 0..total {
        let msg = match grace_deadline {
            Some(deadline) => {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                match rx.recv_timeout(rem) {
                    Ok(m) => m,
                    Err(_) => break,
                }
            }
            None => match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        let (url, res, ms) = msg;
        match res {
            Ok(v) => {
                candidates.push(json!({"url": url, "ok": true, "latency_ms": ms}));
                if grace_deadline.is_none() {
                    grace_deadline = Some(Instant::now() + FASTEST_ROUTE_GRACE);
                }
                if best.as_ref().is_none_or(|(_, _, best_ms)| ms < *best_ms) {
                    best = Some((url, v, ms));
                }
            }
            Err(e) => {
                candidates.push(json!({"url": url, "ok": false, "latency_ms": ms}));
                last_err = e;
            }
        }
    }

    let (outcome, ms) = match best {
        Some((url, mut v, best_ms)) => {
            v["reached_via"] = serde_json::json!(&url);
            v["candidates"] = serde_json::json!(candidates);
            s.peer_urls
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .insert(peer.id.clone(), url);
            (Ok(v), best_ms)
        }
        None => (Err(last_err), 0),
    };
    s.peers
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .entry(peer.id.clone())
        .or_default()
        .record(outcome, ms);
}

pub fn spawn_all(shared: &Arc<Shared>) {
    let config = &shared.config;

    for tier in config.tiers.clone() {
        let s = Arc::clone(shared);
        every(
            &format!("probe-{}", tier.name),
            Duration::from_secs(tier.probe_interval_secs),
            move || {
                let (outcome, ms) = timed(|| probe_tier(&tier));
                s.set_tier_probe(&tier.name, outcome, ms);
            },
        );
    }

    for peer in config.peers.clone() {
        let s = Arc::clone(shared);
        every(
            &format!("peer-{}", peer.id),
            Duration::from_secs(config.intervals.peer_secs),
            move || probe_peer(&s, &peer),
        );
    }

    if let Some(account) = config.hai_account.clone() {
        let s = Arc::clone(shared);
        every(
            "hai-account",
            Duration::from_secs(account.interval_secs),
            move || {
                let (outcome, ms) = timed(|| {
                    let headers = bearer(Some(&account.auth_env))?;
                    let credits = get_json(
                        &account.base_url,
                        "/credits",
                        &headers,
                        Duration::from_secs(10),
                    )?;
                    let balance = credits
                        .get("balanceJpy")
                        .and_then(|b| {
                            b.as_str()
                                .map(str::to_owned)
                                .or_else(|| Some(b.to_string()))
                        })
                        .unwrap_or_default();
                    let numeric = balance.parse::<f64>().ok();
                    let low = numeric.is_some_and(|b| b < account.low_balance_jpy);
                    Ok(json!({
                        "balance_jpy": balance,
                        "held_jpy": credits.get("heldJpy"),
                        "low_balance": low,
                    }))
                });
                let mut slot = s.account.write().unwrap_or_else(|p| p.into_inner());
                slot.get_or_insert_with(Default::default)
                    .record(outcome, ms);
            },
        );
    }

    if config.node.role == NodeRole::Cognition {
        let s = Arc::clone(shared);
        every(
            "gpu",
            Duration::from_secs(config.intervals.gpu_secs),
            move || {
                let (outcome, ms) = timed(gpu_snapshot);
                let mut slot = s.gpu.write().unwrap_or_else(|p| p.into_inner());
                slot.get_or_insert_with(Default::default)
                    .record(outcome, ms);
            },
        );
    }

    if let Some(nas) = config.nas.clone() {
        let s = Arc::clone(shared);
        let in_flight = Arc::new(AtomicBool::new(false));
        every(
            "nas-probe",
            Duration::from_secs(config.intervals.nas_probe_secs),
            move || {
                let (outcome, ms) = timed(|| {
                    probe_nas(
                        &nas.root,
                        &nas.marker,
                        &s.config.node.id,
                        Duration::from_secs(nas.probe_timeout_secs),
                        &in_flight,
                    )
                });
                s.nas
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .record(outcome, ms);
            },
        );

        let s = Arc::clone(shared);
        let root = config
            .nas
            .as_ref()
            .map(|n| n.root.clone())
            .unwrap_or_default();
        every(
            "nas-sync",
            Duration::from_secs(config.intervals.sync_secs),
            move || {
                if !s.nas_healthy() {
                    return;
                }
                let now = unix_now();
                {
                    let mut sync = s.sync.write().unwrap_or_else(|p| p.into_inner());
                    sync.in_progress_since = now;
                    sync.last_run = now;
                }
                // Stage the node's working state for whole-file delivery:
                // commitments/tasks/approvals reach `state/<node>/` on the
                // NAS within one sync interval, so an SSD loss is covered
                // by the latest copy, not just by the event journals.
                stage_state(&s);
                // Blocking here is acceptable: this thread does nothing else.
                let report = s.spool.deliver(&root);
                let mut sync = s.sync.write().unwrap_or_else(|p| p.into_inner());
                sync.in_progress_since = 0;
                sync.total_delivered_files += report.delivered_files;
                if report.error.is_none() {
                    sync.last_success = unix_now();
                } else {
                    // Let the prober re-establish health before the next attempt.
                    s.nas.write().unwrap_or_else(|p| p.into_inner()).healthy = false;
                }
                sync.last = report;
            },
        );
    }

    let s = Arc::clone(shared);
    every(
        "heartbeat",
        Duration::from_secs(config.intervals.heartbeat_secs),
        move || heartbeat(&s),
    );

    if config.node.role == NodeRole::Continuity
        && let Some(snapshot) = config.snapshot.clone()
    {
        let s = Arc::clone(shared);
        every(
            "snapshot",
            Duration::from_secs(snapshot.interval_secs),
            move || {
                let result = take_snapshot(&s, &snapshot.database, snapshot.spool_keep);
                let value = match result {
                    Ok(path) => json!({"ok": true, "at": iso8601(unix_now()), "staged": path}),
                    Err(e) => json!({"ok": false, "at": iso8601(unix_now()), "error": e}),
                };
                *s.snapshot.write().unwrap_or_else(|p| p.into_inner()) = value;
            },
        );
    }
}

/// Copy `current_state/*.json` into the spool under `state/<node>/` so the
/// sync loop's whole-file delivery carries them to the NAS. Staged copies
/// replace whatever is waiting, so at most one interval of changes can be
/// pending and the NAS always holds the newest version that was healthy
/// at delivery time.
fn stage_state(s: &Shared) {
    let dir = s.config.paths.current_state();
    let node = &s.config.node.id;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.extension().is_some_and(|e| e == "json")
            && let Ok(staged) = s.spool.stage_file(&format!("state/{node}/{name}"))
        {
            let _ = std::fs::copy(&path, &staged);
        }
    }
}

/// Write-probe the NAS without letting a hung mount block the caller.
fn probe_nas(
    root: &Path,
    marker: &str,
    node: &str,
    timeout: Duration,
    in_flight: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if in_flight.swap(true, Ordering::SeqCst) {
        return Err("previous NAS probe still blocked (mount hung?)".to_owned());
    }
    let root = root.to_path_buf();
    let marker = root.join(marker);
    let probe = root.join(format!(".probe-{node}"));
    let flag = Arc::clone(in_flight);
    let outcome = call_with_timeout(timeout, move || {
        let result = (|| {
            if !marker.is_file() {
                return Err("marker missing (NAS not mounted or not provisioned)".to_owned());
            }
            std::fs::write(&probe, iso8601(unix_now())).map_err(|e| format!("write: {e}"))?;
            std::fs::remove_file(&probe).map_err(|e| format!("remove: {e}"))?;
            Ok(json!({"writable": true}))
        })();
        flag.store(false, Ordering::SeqCst);
        result
    });
    outcome.unwrap_or_else(|| Err(format!("NAS probe exceeded {}s", timeout.as_secs())))
}

fn gpu_snapshot() -> Result<Value, String> {
    let out = run_with_timeout(
        "nvidia-smi",
        &[
            "--query-gpu=index,name,memory.used,memory.total,utilization.gpu,temperature.gpu",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_secs(10),
    )
    .ok_or("nvidia-smi unavailable or timed out")?;
    if !out.success {
        return Err("nvidia-smi failed".to_owned());
    }
    let gpus: Vec<Value> = out
        .stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(',').map(str::trim).collect();
            (f.len() == 6).then(|| {
                json!({
                    "index": f[0], "name": f[1],
                    "memory_used_mib": f[2].parse::<u64>().ok(),
                    "memory_total_mib": f[3].parse::<u64>().ok(),
                    "utilization_pct": f[4].parse::<u64>().ok(),
                    "temperature_c": f[5].parse::<u64>().ok(),
                })
            })
        })
        .collect();
    Ok(Value::Array(gpus))
}

/// Persist `current_state/state.json` locally and journal a heartbeat.
pub fn heartbeat(shared: &Shared) {
    let health = shared.health();
    let path = shared.config.paths.current_state().join("state.json");
    let doc = json!({"heartbeat_at": iso8601(unix_now()), "health": health});
    if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
        let _ = atomic_write(&path, &bytes);
    }
    let _ = shared.spool.append("logs/heartbeat", health);
}

/// Online snapshot of the canonical store into the spool (`VACUUM INTO`).
fn take_snapshot(shared: &Shared, database: &Path, keep: usize) -> Result<String, String> {
    if !database.is_file() {
        return Err(format!("{} does not exist", database.display()));
    }
    let node = &shared.config.node.id;
    let dir = format!("memory/snapshots/{node}");
    let name = format!("{}.sqlite", file_stamp(unix_now()));
    let final_path = shared
        .spool
        .stage_file(&format!("{dir}/{name}"))
        .map_err(|e| e.to_string())?;
    // `.tmp-` keeps the syncer away until the snapshot is complete.
    let tmp = final_path.with_file_name(format!("{name}.tmp-snapshot"));
    let _ = std::fs::remove_file(&tmp);
    let conn = rusqlite::Connection::open_with_flags(
        database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open: {e}"))?;
    conn.busy_timeout(Duration::from_secs(30))
        .map_err(|e| format!("busy_timeout: {e}"))?;
    conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
        .map_err(|e| format!("vacuum into: {e}"))?;
    std::fs::rename(&tmp, &final_path).map_err(|e| format!("rename: {e}"))?;
    shared
        .spool
        .trim_staged(&dir, keep)
        .map_err(|e| format!("trim: {e}"))?;
    Ok(format!("{dir}/{name}"))
}

#[cfg(test)]
mod tests {
    /// One-shot HTTP server answering `/health` with a small JSON body.
    fn health_server() -> (String, thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let handle = thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = r#"{"node":"mac"}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, handle)
    }

    #[test]
    fn a_peer_is_reached_on_its_alternate_address() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let dead_url = format!("http://{}", dead.local_addr().expect("addr"));
        drop(dead);
        let (alive_url, server) = health_server();
        let dir = tempfile::tempdir().expect("tempdir");
        let config: crate::config::Config = serde_json::from_value(json!({
            "node": {"id": "pi", "role": "continuity", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "peers": [{"id": "mac", "role": "cognition", "url": dead_url,
                       "alt_urls": [alive_url]}]
        }))
        .expect("config");
        config.validate().expect("valid");
        let peer = config.peers[0].clone();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "pi").expect("spool");
        let shared = Shared::new(config, spool, 1, None);
        assert_eq!(shared.peer_url(&peer), dead_url, "primary until probed");
        probe_peer(&shared, &peer);
        server.join().expect("server");
        assert_eq!(shared.peer_url(&peer), alive_url);
        let peers = shared.peers.read().expect("peers");
        assert!(peers["mac"].healthy);
        assert_eq!(peers["mac"].detail["reached_via"], json!(alive_url));
    }

    #[test]
    fn probe_peer_and_client_discover_pick_fastest_healthy_route() {
        use std::io::{Read, Write};
        let slow = std::net::TcpListener::bind("127.0.0.1:0").expect("bind slow");
        let slow_url = format!("http://{}", slow.local_addr().expect("addr"));
        let slow_handle = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = slow.accept() {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf);
                    thread::sleep(Duration::from_millis(90));
                    let body = r#"{"ok":true,"route":"slow"}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                }
            }
        });

        let fast = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fast");
        let fast_url = format!("http://{}", fast.local_addr().expect("addr"));
        let fast_handle = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = fast.accept() {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf);
                    let body = r#"{"ok":true,"route":"fast"}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                }
            }
        });

        // 1. probe_peer picks the faster alt_url even though slow_url is primary.
        let dir = tempfile::tempdir().expect("tempdir");
        let config: crate::config::Config = serde_json::from_value(json!({
            "node": {"id": "mac", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "peers": [{"id": "pi", "role": "continuity", "url": slow_url,
                       "alt_urls": [fast_url]}]
        }))
        .expect("config");
        let peer = config.peers[0].clone();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "mac").expect("spool");
        let shared = Shared::new(config, spool, 1, None);
        probe_peer(&shared, &peer);
        assert_eq!(shared.peer_url(&peer), fast_url);

        // 2. client::discover picks the faster URL across concurrent candidates.
        let chosen = crate::client::discover(&[slow_url.clone(), fast_url.clone()])
            .expect("discover fastest");
        assert_eq!(chosen, fast_url);

        let _ = slow_handle.join();
        let _ = fast_handle.join();
    }

    use super::*;

    #[test]
    fn nas_probe_requires_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = Arc::new(AtomicBool::new(false));
        let err = probe_nas(dir.path(), ".m", "pi", Duration::from_secs(2), &flag)
            .expect_err("no marker");
        assert!(err.contains("marker"));
        std::fs::write(dir.path().join(".m"), "").expect("marker");
        probe_nas(dir.path(), ".m", "pi", Duration::from_secs(2), &flag).expect("writable");
        assert!(!dir.path().join(".probe-pi").exists());
    }

    #[test]
    fn stuck_probe_is_reported_not_repeated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = Arc::new(AtomicBool::new(true));
        let err = probe_nas(dir.path(), ".m", "pi", Duration::from_secs(1), &flag)
            .expect_err("in flight");
        assert!(err.contains("blocked"));
    }

    #[test]
    fn missing_credential_is_named_not_leaked() {
        let err = bearer(Some("KAMIMUSUHI_TEST_UNSET_VAR")).expect_err("unset");
        assert!(err.contains("KAMIMUSUHI_TEST_UNSET_VAR"));
    }

    #[test]
    fn catalog_miss_is_explicit_in_the_probe_detail() {
        use kamimusuhi_testkit::http_fixture::{FixtureResponse, FixtureServer};

        let catalog = r#"{"data":[{"id":"other-model"}]}"#;
        let server = FixtureServer::always(FixtureResponse::RawHttp {
            response: format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{catalog}",
                catalog.len()
            ),
        })
        .expect("fixture");
        let tier: crate::config::TierConfig = serde_json::from_value(json!({
            "name": "hai", "billing": "subscription", "base_url": server.base_url(),
            "model": "configured-model", "privacy_ok_for_private_memory": true
        }))
        .expect("tier");
        let detail = probe_tier(&tier).expect("catalog");
        assert_eq!(detail["configured_model_listed"], false);
        assert_eq!(detail["models"], 1);
    }
}

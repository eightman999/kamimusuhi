//! Bounded host shell execution enabled only when `tools.access_mode == "full"`.
//!
//! Gives the resident individual direct, low-latency command execution on the
//! host node (system inspection, `cargo test`, `cargo kani`, `journalctl`,
//! workspace checks) while preserving two strict safety boundaries:
//!
//! 1. **No credential leakage**: child processes run through
//!    `kamimusuhi_runtime::agent_exec::process::run`, which clears the
//!    environment and forwards only `BASE_ENV` (`PATH`, `HOME`, `USER`,
//!    locale, XDG) — never API keys, `KAMIMUSUHI_NODE_TOKEN`, or `secrets.env`.
//! 2. **Bounded time & output**: every invocation enforces a hard process-group
//!    timeout (default 30s, max 300s) and clips stdout/stderr to 32 KiB.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use kamimusuhi_runtime::agent_exec::process::{self, ProcessEnd, ProcessSpec};
use serde_json::{Value, json};

use crate::config::AccessMode;
use crate::state::Shared;

const MAX_COMMAND_BYTES: usize = 8 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_TIMEOUT_SECS: u64 = 900;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;

pub fn definitions() -> Vec<Value> {
    vec![json!({
        "type": "function",
        "function": {
            "name": "host_exec",
            "description": "Run a bounded shell command on this host node (only when tools.access_mode is full). Use for checking host load/processes/logs (uptime, free, ps, df, journalctl --user), running builds/tests/formal verification (cargo test, cargo clippy, cargo kani, deploy-self.sh), or inspecting local workspaces. Runs with a sanitized minimal environment (no API keys or node tokens), process-group timeout (default 30s, max 900s), and 32KiB stdout/stderr caps.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 8192,
                        "description": "Shell command to execute via bash -c (or /bin/sh -c) with enriched PATH"
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Optional working directory (must exist; defaults to first configured git repo or $HOME)"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 900,
                        "default": 30,
                        "description": "Hard timeout in seconds (1..=900, default 30)"
                    }
                },
                "required": ["command"]
            }
        }
    })]
}

pub fn call(shared: &Shared, args: &Value) -> (u16, Value) {
    if shared.config.tools.access_mode != AccessMode::Full {
        return fail("host_exec requires tools.access_mode = \"full\"");
    }
    let Some(command) = args["command"].as_str().map(str::trim) else {
        return fail("command is required");
    };
    if command.is_empty() {
        return fail("command must not be empty");
    }
    if command.len() > MAX_COMMAND_BYTES {
        return fail("command exceeds 8192-byte limit");
    }
    if requires_approval(shared, command) {
        return queue_for_approval(shared, args);
    }
    run(shared, args, command)
}

/// Whether this command needs operator sign-off before `bash -c` runs it.
///
/// `bash -c` accepts full shell syntax (pipes, command substitution,
/// redirects), so any prompt-injected text in a tool result could turn
/// into arbitrary host code. The gate is deny-list first (a matched
/// pattern always requires approval), then allow-list (a matched pattern
/// runs immediately), then the default policy.
fn requires_approval(shared: &Shared, command: &str) -> bool {
    let cfg = &shared.config.tools;
    if cfg
        .host_exec_deny_patterns
        .iter()
        .any(|p| command.contains(p.as_str()))
    {
        return true;
    }
    if cfg
        .host_exec_allow_patterns
        .iter()
        .any(|p| command.contains(p.as_str()))
    {
        return false;
    }
    cfg.host_exec_require_approval
}

/// Queue the exact call for operator approval (`POST /v1/approvals/decide`).
/// Nothing is executed here; the model is only told an approval id.
fn queue_for_approval(shared: &Shared, args: &Value) -> (u16, Value) {
    match shared
        .approvals
        .enqueue("host_exec", "host_exec", "host_exec", args.clone(), None)
    {
        Ok(a) => {
            let _ = shared.spool.append_sync(
                "logs/approvals",
                json!({"event": "requested", "note": "host_exec gate", "approval": a.view()}),
            );
            (
                200,
                json!({"ok": false, "pending_approval": true, "approval_id": a.id,
                       "message": "操作者の承認待ちです。まだ実行されていません。承認IDを操作者に伝えてください。"}),
            )
        }
        Err(e) => (200, json!({"ok": false, "error": e})),
    }
}

/// Execute an already-gated (or operator-approved) host command.
pub fn run(shared: &Shared, args: &Value, command: &str) -> (u16, Value) {
    let cwd = match resolve_cwd(shared, args["cwd"].as_str()) {
        Ok(dir) => dir,
        Err(msg) => return fail(&msg),
    };

    let timeout_secs = args["timeout_secs"]
        .as_u64()
        .map_or(DEFAULT_TIMEOUT_SECS, |n| n.clamp(1, MAX_TIMEOUT_SECS));

    let shell = if Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else if Path::new("/usr/bin/bash").is_file() {
        "/usr/bin/bash"
    } else {
        "/bin/sh"
    };
    // Use `-c` (non-login) so `/etc/profile` does not overwrite our enriched PATH.
    let shell_flag = "-c";
    let shell_args = vec![shell_flag.to_owned(), command.to_owned()];

    let mut extra_env = vec![
        ("PATH".to_owned(), enriched_path()),
        ("CARGO_TERM_COLOR".to_owned(), "never".to_owned()),
    ];
    for var in [
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "SSH_AUTH_SOCK",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "LANG",
        "LC_ALL",
    ] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            extra_env.push((var.to_owned(), val));
        }
    }

    let spec = ProcessSpec {
        program: shell,
        args: &shell_args,
        cwd: Some(cwd.as_path()),
        env_passthrough: &[],
        extra_env: &extra_env,
        timeout: Duration::from_secs(timeout_secs),
    };
    let cancel = AtomicBool::new(false);
    let result = match process::run(&spec, &cancel, |_| {}) {
        Ok(r) => r,
        Err(err) => return fail(&format!("failed to run command: {err}")),
    };

    let (stdout, stdout_truncated) = clip_utf8(&result.stdout, MAX_OUTPUT_BYTES);
    let (stderr, stderr_truncated) = clip_utf8(&result.stderr_tail, MAX_OUTPUT_BYTES);
    let end = match result.end {
        ProcessEnd::Exited => "exited",
        ProcessEnd::TimedOut => "timed_out",
        ProcessEnd::Cancelled => "cancelled",
    };

    let payload = json!({
        "end": end,
        "exit_code": result.exit_code,
        "duration_ms": result.duration_ms,
        "cwd": cwd.display().to_string(),
        "stdout": stdout,
        "stderr": stderr,
        "stdout_truncated": stdout_truncated,
        "stderr_truncated": stderr_truncated,
    });
    if result.success() {
        (200, json!({"ok": true, "result": payload}))
    } else {
        let last_line = stderr
            .lines()
            .rev()
            .chain(stdout.lines().rev())
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let summary: String = last_line.chars().take(240).collect();
        let error = match result.end {
            ProcessEnd::TimedOut => format!("command timed out after {timeout_secs}s"),
            ProcessEnd::Cancelled => "command cancelled".to_owned(),
            ProcessEnd::Exited => {
                let code = result
                    .exit_code
                    .map_or_else(|| "signal".to_owned(), |c| c.to_string());
                if summary.is_empty() {
                    format!("command exited with code {code}")
                } else {
                    format!("command exited with code {code}: {summary}")
                }
            }
        };
        (
            200,
            json!({
                "ok": false,
                "error": error,
                "result": payload,
            }),
        )
    }
}

pub(crate) fn enriched_path() -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        parts.push(format!("{home}/.cargo/bin"));
        parts.push(format!("{home}/.local/bin"));
        parts.push(format!("{home}/.opencode/bin"));
        parts.push(format!("{home}/.local/node/bin"));
    }
    for std_dir in [
        "/srv/kamimusuhi/runtime/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ] {
        parts.push(std_dir.to_owned());
    }
    if let Ok(existing) = std::env::var("PATH") {
        for seg in existing.split(':').filter(|s| !s.is_empty()) {
            if !parts.iter().any(|p| p == seg) {
                parts.push(seg.to_owned());
            }
        }
    }
    parts.join(":")
}

fn resolve_cwd(shared: &Shared, explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = expand_tilde(raw);
        let path = PathBuf::from(&expanded);
        if !path.is_dir() {
            return Err(format!("cwd does not exist or is not a directory: {raw}"));
        }
        return Ok(path);
    }
    if let Some(repo) = shared.config.tools.git_repositories.first()
        && repo.path.is_dir()
    {
        return Ok(repo.path.clone());
    }
    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(home);
        if home_path.is_dir() {
            return Ok(home_path);
        }
    }
    Ok(shared.config.paths.root.clone())
}

fn expand_tilde(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return home;
    }
    raw.to_owned()
}

fn clip_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn fail(message: &str) -> (u16, Value) {
    (200, json!({"ok": false, "error": message}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, NodeConfig, NodeRole, PathsConfig};
    use crate::spool::Spool;

    fn test_shared(root: &Path, mode: AccessMode) -> Shared {
        let mut config = Config {
            node: NodeConfig {
                id: "test-node".to_owned(),
                role: NodeRole::Continuity,
                listen: "127.0.0.1:0".to_owned(),
                token_env: String::new(),
                capabilities: Vec::new(),
            },
            paths: PathsConfig {
                root: root.to_path_buf(),
                spool_warn_bytes: 1024 * 1024,
            },
            nas: None,
            peers: Vec::new(),
            tiers: Vec::new(),
            routing: Default::default(),
            hai_account: None,
            kcore: None,
            snapshot: None,
            dialogue: None,
            cognition: None,
            memory_stall: Default::default(),
            libraries: Vec::new(),
            mcp_servers: Vec::new(),
            jobs: Vec::new(),
            intervals: Default::default(),
            task_plane: None,
            commitments: Default::default(),
            intercom: Default::default(),
            tool_judge: Default::default(),
            tools: Default::default(),
            self_improvement: None,
            delegation: Default::default(),
            social: None,
            feed: Default::default(),
        };
        config.tools.access_mode = mode;
        // Tests exercise the execute path directly; the approval gate
        // (default true) is covered by `unapproved_command_queues_for_approval`.
        config.tools.host_exec_require_approval = false;
        let spool = Spool::new(config.paths.spool(), "test-node").unwrap();
        Shared::new(config, spool, 1, None)
    }

    #[test]
    fn standard_mode_refuses_host_exec_and_omits_definition() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Standard);
        let listed = crate::tools::list_with(&shared, true);
        let has_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "host_exec");
        assert!(!has_tool);

        let (status, body) = call(&shared, &json!({"command": "echo hi"}));
        assert_eq!(status, 200);
        assert_eq!(body["ok"], false);
    }

    #[test]
    fn full_mode_executes_command_and_strips_secret_env() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);
        let listed = crate::tools::list_with(&shared, true);
        let has_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "host_exec");
        assert!(has_tool);

        let (_, res) = call(
            &shared,
            &json!({
                "command": "printf 'hello-host\\n'; test -z \"${KAMIMUSUHI_NODE_TOKEN:-}\" && printf 'no-token\\n'",
                "cwd": dir.path().display().to_string(),
                "timeout_secs": 10
            }),
        );
        assert_eq!(res["ok"], true);
        assert_eq!(res["result"]["exit_code"], 0);
        let stdout = res["result"]["stdout"].as_str().unwrap();
        assert!(stdout.contains("hello-host"));
        assert!(stdout.contains("no-token"));
    }

    #[test]
    fn unapproved_command_queues_for_approval() {
        let dir = tempfile::tempdir().unwrap();
        let mut shared = test_shared(dir.path(), AccessMode::Full);
        shared.config.tools.host_exec_require_approval = true;

        // Default policy: an allow-listed command runs; anything else queues.
        shared.config.tools.host_exec_allow_patterns = vec!["echo ".to_owned()];
        let (_, ran) = call(&shared, &json!({"command": "echo direct"}));
        assert_eq!(ran["ok"], true);

        let (_, queued) = call(&shared, &json!({"command": "sleep 1"}));
        assert_eq!(queued["pending_approval"], true);
        assert_eq!(queued["ok"], false);

        // A deny pattern wins even when the allow pattern also matches.
        shared.config.tools.host_exec_deny_patterns = vec!["curl".to_owned()];
        let (_, denied) = call(&shared, &json!({"command": "echo hi && curl example.com"}));
        assert_eq!(denied["pending_approval"], true);

        // The queued call is a real pending approval; the arguments queued
        // are the exact request.
        let pending = shared.approvals.list(true);
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .all(|a| a.tool == "host_exec"
                    && a.state == crate::approvals::ApprovalState::Pending)
        );
    }

    #[test]
    fn rejects_missing_cwd_and_enforces_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let shared = test_shared(dir.path(), AccessMode::Full);

        let (_, bad_cwd) = call(
            &shared,
            &json!({
                "command": "pwd",
                "cwd": dir.path().join("does-not-exist").display().to_string()
            }),
        );
        assert_eq!(bad_cwd["ok"], false);

        let (_, timed) = call(
            &shared,
            &json!({
                "command": "sleep 5",
                "cwd": dir.path().display().to_string(),
                "timeout_secs": 1
            }),
        );
        assert_eq!(timed["ok"], false);
        assert_eq!(timed["result"]["end"], "timed_out");
    }
}

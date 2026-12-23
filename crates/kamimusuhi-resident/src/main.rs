use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use kamimusuhi_resident::config::{Config, DEFAULT_CONFIG_PATH, NodeRole};
use kamimusuhi_resident::spool::Spool;
use kamimusuhi_resident::state::Shared;
use kamimusuhi_resident::util::{atomic_write, unix_now};
use kamimusuhi_resident::{kcore, probes, server, status};
use serde_json::{Value, json};

mod local;

const USAGE: &str = "\
kamimusuhi setup  --root <new-directory> --model <local-model-id> [--port 7860] [--provider-port 11434] [--json]
kamimusuhi doctor [--config <path>] [--json]              offline configuration and continuity checks
kamimusuhi serve  [--config <path>]
kamimusuhi status [--config <path>] [--url <node-url>] [--json]
kamimusuhi ask    [--config <path>] [--url <node-url>] [--model <m>] [--json] <text>   model proxy
kamimusuhi talk   [--config <path>] [--url <node-url>] [--subject <id>] [--json] <text>   one turn with memory
kamimusuhi chat   [--config <path>] [--url <node-url>] [--subject <id>]     talk with the individual (REPL)
kamimusuhi library list | tree <lib> [dir] | file <lib> <path> [offset] | search <lib> <text> [dir]
kamimusuhi approvals [--url <node-url>] [--json]
kamimusuhi approve <id> [--url <node-url>] [--json]
kamimusuhi reject <id> [--url <node-url>] [--json]
kamimusuhi agents [health | models [query] | refresh | status <task> | cancel <task>
                   | delegate <auto|executor|executor:model> <workspace> <objective…>
                   | delegate-write <executor[:model]|auto> <workspace> <objective…>
                   | apply <task> | discard <task>
                   | continue <task> <instruction…> | accept <task> | reject <task>
                   | stats | eval <workspace> <executor[:model]>… | eval-report <run>]
kamimusuhi commit [list [--all] | show <id> | new <goal…> | note <id> <text…>
                   | resume <id> [answer…] | close <id> | abandon <id> [reason…] | metrics]
kamimusuhi intercom [status | list [--all] | show <conv> | send <peer> <text…>
                   | open <peer> [turns] [text…] | close <conv> [text…] | retry [id]]
kamimusuhi say <peer> <text…>   send a message to the sister individual on <peer>
kamimusuhi node [--url <node-url>]        light/heavy node state (mode, goal, queue, peers)
kamimusuhi task list | show <id> | retry <id> | cancel <id>
kamimusuhi task submit <type> [payload-json] [--url <node-url>]
          e.g. kamimusuhi task submit node.ping
               kamimusuhi task submit llm.generate '{\"messages\":[...],\"requires\":[\"llm.generate\"]}'
kamimusuhi check-config [--config <path>]

Default config: /srv/kamimusuhi/config/resident.json (or $KAMIMUSUHI_CONFIG).
Remote --url needs the node token ($KAMIMUSUHI_NODE_TOKEN or ~/.config/kamimusuhi/node_token).
chat/talk without --url or explicit config try $KAMIMUSUHI_URL, else ~/.config/kamimusuhi/nodes.
Use -- before literal text beginning with a flag. --help / --version are offline.
status exits 0 when healthy, 1 when degraded, 2 when the node is unreachable.";

struct Args {
    command: String,
    config: PathBuf,
    explicit_config: bool,
    url: Option<String>,
    model: String,
    json: bool,
    all: bool,
    subject: Option<String>,
    text: Vec<String>,
}

impl Args {
    fn client_url(&self) -> Result<String, String> {
        use kamimusuhi_resident::client;

        if let Some(url) = &self.url {
            return Ok(url.clone());
        }
        // A supplied config must fail locally if broken, never redirect the
        // request to a different individual through discovery.
        let local = self.explicit_config
            || match self.command.as_str() {
                "talk" | "chat" => false,
                "ask" | "status" => true,
                _ => self.config.is_file(),
            };
        if local {
            local_url(&self.config)
        } else {
            client::discover(&client::candidates(None))
        }
    }
}

fn parse() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let command = it.next().ok_or(USAGE)?;
    let mut args = Args {
        command,
        explicit_config: std::env::var_os("KAMIMUSUHI_CONFIG").is_some(),
        config: std::env::var_os("KAMIMUSUHI_CONFIG")
            .map_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH), PathBuf::from),
        url: None,
        model: "kamimusuhi".to_owned(),
        json: false,
        all: false,
        subject: None,
        text: Vec::new(),
    };
    while let Some(arg) = it.next() {
        let value = |it: &mut std::iter::Skip<std::env::Args>| {
            it.next()
                .filter(|s| !s.trim().is_empty() && !s.starts_with("--"))
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--config" => {
                args.explicit_config = true;
                args.config = value(&mut it)?.into();
            }
            "--url" => args.url = Some(value(&mut it)?),
            "--model" if args.command == "ask" => args.model = value(&mut it)?,
            "--all"
                if matches!(args.command.as_str(), "commit" | "commitments" | "intercom")
                    && args.text.first().is_some_and(|s| s == "list") =>
            {
                args.all = true
            }
            "--json" if matches!(args.command.as_str(), "serve" | "chat" | "check-config") => {
                return Err("this command does not accept --json".to_owned());
            }
            "--json" => args.json = true,
            "--subject" if matches!(args.command.as_str(), "chat" | "talk") => {
                args.subject = Some(value(&mut it)?)
            }
            "-h" | "--help" => {
                args.command = "help".to_owned();
                break;
            }
            "--" => {
                args.text.extend(it);
                break;
            }
            _ if arg.starts_with("--")
                && matches!(
                    args.command.as_str(),
                    "talk"
                        | "ask"
                        | "chat"
                        | "doctor"
                        | "serve"
                        | "status"
                        | "check-config"
                        | "approvals"
                        | "approve"
                        | "reject"
                ) =>
            {
                return Err("unknown option; use --help or put -- before literal text".to_owned());
            }
            _ => args.text.push(arg),
        }
    }
    if !args.text.is_empty()
        && matches!(
            args.command.as_str(),
            "doctor" | "check-config" | "status" | "serve" | "chat" | "approvals"
        )
    {
        return Err("unexpected argument; see --help".to_owned());
    }
    if matches!(args.command.as_str(), "approve" | "reject")
        && (args.text.len() != 1 || args.text[0].trim().is_empty())
    {
        return Err("supply exactly one approval id".into());
    }
    if args.url.is_some() && matches!(args.command.as_str(), "doctor" | "check-config" | "serve") {
        return Err("local commands use --config, not --url".to_owned());
    }
    Ok(args)
}

fn local_url(config_path: &std::path::Path) -> Result<String, String> {
    let config = Config::load(config_path)?;
    let port = config
        .node
        .listen
        .rsplit_once(':')
        .map(|(_, p)| p.to_owned())
        .ok_or("node.listen has no port")?;
    let host = if config.node.listen.starts_with('[') {
        "[::1]"
    } else {
        "127.0.0.1"
    };
    Ok(format!("http://{host}:{port}"))
}

/// Monotonic per-node start counter, persisted in current_state/.
fn next_boot_epoch(config: &Config) -> Result<u64, String> {
    let path = config.paths.current_state().join("boot_epoch");
    let previous = match std::fs::read_to_string(&path) {
        Ok(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|_| "invalid boot_epoch; check current_state")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(format!("read boot_epoch: {e}")),
    };
    let next = previous.checked_add(1).ok_or("boot_epoch exhausted")?;
    atomic_write(&path, next.to_string().as_bytes())
        .map_err(|e| format!("write boot_epoch: {e}"))?;
    Ok(next)
}

fn serve(args: &Args) -> Result<(), String> {
    let config = Config::load(&args.config)?;
    // A busy port must not start scheduled jobs or record a successful boot.
    let listener = std::net::TcpListener::bind(&config.node.listen)
        .map_err(|e| format!("listen {}: {e}", config.node.listen))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    for dir in [
        config.paths.spool(),
        config.paths.current_state(),
        config.paths.cache(),
        config.paths.runtime(),
    ] {
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let _lease = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.paths.current_state().join("resident.lock"))
        .map_err(|e| format!("resident lock: {e}"))?;
    _lease
        .try_lock()
        .map_err(|e| format!("resident root already in use or cannot be locked: {e}"))?;
    let token = std::env::var(&config.node.token_env)
        .ok()
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_owned());
    if token.is_none() {
        eprintln!(
            "warning: {} unset; only loopback clients can use /status and /v1",
            config.node.token_env
        );
    }
    let epoch = next_boot_epoch(&config)?;
    let spool =
        Spool::new(config.paths.spool(), &config.node.id).map_err(|e| format!("spool: {e}"))?;
    let kcore_config = config.kcore.clone();
    let role = config.node.role;
    let shared = Arc::new(Shared::new(config, spool, epoch, token));
    let _ = shared.spool.append_sync(
        "logs/lifecycle",
        json!({"event": "start", "boot_epoch": epoch, "version": env!("CARGO_PKG_VERSION"),
               "role": role.as_str(), "unix": unix_now()}),
    );
    probes::spawn_all(&shared);
    for server in &shared.mcp {
        server.supervise();
    }
    kamimusuhi_resident::jobs::spawn_all(&shared);
    kamimusuhi_resident::task_orchestrator::spawn(&shared);
    kamimusuhi_resident::commitments::spawn(&shared);
    kamimusuhi_resident::intercom::spawn(&shared);
    kamimusuhi_resident::delegation::spawn(&shared);
    kamimusuhi_resident::task_review::spawn(&shared);
    kamimusuhi_resident::identity::consume_pending_self_accept_on_boot(&shared);
    kamimusuhi_resident::cognition::spawn(&shared);
    kamimusuhi_resident::memory_stall::spawn(&shared);
    kamimusuhi_resident::social::spawn(&shared);
    kamimusuhi_resident::feed::spawn(&shared);
    if role == NodeRole::Continuity
        && let Some(k) = kcore_config
    {
        kcore::spawn(&shared, k);
    }
    eprintln!(
        "kamimusuhi-resident {} node={} role={} listen={} epoch={epoch}",
        env!("CARGO_PKG_VERSION"),
        shared.config.node.id,
        role.as_str(),
        bound
    );
    server::serve_listener(&shared, listener).map_err(|e| format!("listen {bound}: {e}"))
}

fn run() -> Result<ExitCode, String> {
    if std::env::args().nth(1).as_deref() == Some("setup") {
        return local::setup(std::env::args().skip(2));
    }
    let args = parse()?;
    match args.command.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            return Ok(ExitCode::SUCCESS);
        }
        "--version" | "-V" => {
            println!("kamimusuhi {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        "doctor" => return Ok(local::doctor(&args.config, args.json)),
        "serve" => return serve(&args).map(|()| ExitCode::SUCCESS),
        "check-config" => {
            Config::load(&args.config)?;
            println!("config ok: {}", args.config.display());
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let token = kamimusuhi_resident::client::token();
    match args.command.as_str() {
        "status" => {
            let url = args.client_url()?;
            match status::fetch(&url, token.as_deref()) {
                Ok(doc) => {
                    let (text, ok) = status::render(&doc);
                    if args.json {
                        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
                    } else {
                        print!("{text}");
                    }
                    Ok(ExitCode::from(if ok { 0 } else { 1 }))
                }
                Err(e) => {
                    if args.json {
                        println!("{}", json!({"ok":false, "error":"status_unavailable"}));
                    } else {
                        println!("resident at {url}: DOWN ({e})");
                    }
                    Ok(ExitCode::from(2))
                }
            }
        }
        "chat" | "talk" => {
            use kamimusuhi_resident::client;
            let subject = args
                .subject
                .clone()
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "local-user".to_owned());
            if !kamimusuhi_resident::dialogue::valid_subject(&subject) {
                return Err(kamimusuhi_resident::dialogue::SUBJECT_ERROR.into());
            }
            let url = args.client_url()?;
            if args.command == "chat" {
                client::repl(&url, token.as_deref(), &subject)?;
            } else {
                let message = args.text.join(" ");
                if message.trim().is_empty() {
                    return Err("talk needs text".to_owned());
                }
                let reply =
                    match client::talk_with_receipt(&url, token.as_deref(), &subject, &message) {
                        Ok(reply) => reply,
                        Err(error) => {
                            if args.json {
                                println!("{}", json!(error));
                            } else {
                                eprintln!("{error}");
                            }
                            return Ok(ExitCode::FAILURE);
                        }
                    };
                if args.json {
                    println!("{reply}");
                } else {
                    println!("{}", reply["response"].as_str().ok_or("missing response")?);
                    client::warn_if_unsaved(&reply);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "approvals" | "approve" | "reject" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            if args.command == "approvals" {
                let list = client::approvals(&url, token.as_deref())?;
                if args.json {
                    println!("{}", json!({"approvals":list}));
                    return Ok(ExitCode::SUCCESS);
                }
                for a in list {
                    println!(
                        "{:<9} {}",
                        a["state"].as_str().unwrap_or("?"),
                        kamimusuhi_resident::status::describe_approval(&a)
                    );
                }
            } else {
                let id = args.text.first().ok_or("approval id required")?;
                let reply = client::decide(&url, token.as_deref(), id, args.command == "approve")?;
                if args.json {
                    println!("{reply}");
                } else {
                    client::print_decision(&reply);
                }
                if reply["ok"] != true {
                    return Ok(ExitCode::FAILURE);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "library" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            let t = |i: usize| args.text.get(i).cloned().unwrap_or_default();
            let action = if args.text.is_empty() {
                "list".to_owned()
            } else {
                t(0)
            };
            let body = match action.as_str() {
                "list" => json!({"action": "list"}),
                "tree" => json!({"action": "tree", "library": t(1), "path": t(2)}),
                "file" => json!({"action": "file", "library": t(1), "path": t(2),
                                 "offset": t(3).parse::<u64>().unwrap_or(0)}),
                "search" => json!({"action": "search", "library": t(1), "q": t(2), "path": t(3)}),
                _ => return Err(USAGE.to_owned()),
            };
            let reply = client::library(&url, token.as_deref(), &body)?;
            if action == "file" && !args.json {
                print!("{}", reply["text"].as_str().unwrap_or_default());
                if let Some(next) = reply["next_offset"].as_u64() {
                    eprintln!("\n[truncated: size={} next_offset={next}]", reply["size"]);
                }
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&reply).unwrap_or_default()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        "agents" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            let t = |i: usize| args.text.get(i).cloned().unwrap_or_default();
            let body = match args.text.first().map_or("health", String::as_str) {
                "health" => json!({"action": "health"}),
                "refresh" => json!({"action": "refresh"}),
                "models" => json!({"action": "models", "query": t(1), "limit": 200}),
                "status" => json!({"action": "status", "id": t(1)}),
                "cancel" => json!({"action": "cancel", "id": t(1)}),
                "continue" => json!({"action": "continue", "id": t(1),
                                     "instruction": args.text.get(2..).unwrap_or_default().join(" ")}),
                "accept" | "reject" => json!({"action": "feedback", "id": t(1),
                                               "verdict": args.text[0]}),
                "stats" => json!({"action": "stats"}),
                "eval" => json!({"action": "eval", "workspace": t(1),
                                 "targets": args.text.get(2..).unwrap_or_default()}),
                "eval-report" => json!({"action": "eval_report", "run_id": t(1)}),
                "apply" | "discard" => json!({"action": args.text[0], "id": t(1)}),
                "delegate" | "delegate-write" => {
                    let target = t(1);
                    let (executor, model) = match target.split_once(':') {
                        Some((e, m)) => (e.to_owned(), m.to_owned()),
                        None => (target.clone(), String::new()),
                    };
                    let permissions = if args.text[0] == "delegate-write" {
                        "workspace_write"
                    } else {
                        "read_only"
                    };
                    json!({"action": "delegate", "executor": executor, "model": model,
                           "permissions": permissions,
                           "workspace": t(2), "objective": args.text.get(3..).unwrap_or_default().join(" ")})
                }
                _ => return Err(USAGE.to_owned()),
            };
            let reply = client::agents(&url, token.as_deref(), &body)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        "commit" | "commitments" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            let t = |i: usize| args.text.get(i).cloned().unwrap_or_default();
            let rest = |from: usize| args.text.get(from..).unwrap_or_default().join(" ");
            let body = match args.text.first().map_or("list", String::as_str) {
                "list" => json!({"action": "list", "all": args.all || args.json}),
                "show" => json!({"action": "show", "id": t(1)}),
                "new" => json!({"action": "create", "goal": rest(1)}),
                "note" => json!({"action": "update", "id": t(1), "note": rest(2)}),
                "resume" => json!({"action": "resume", "id": t(1), "note": rest(2)}),
                "close" => json!({"action": "close", "id": t(1)}),
                "abandon" => json!({"action": "abandon", "id": t(1), "reason": rest(2)}),
                "metrics" => json!({"action": "metrics"}),
                _ => return Err(USAGE.to_owned()),
            };
            let reply = client::commitments(&url, token.as_deref(), &body)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        "intercom" | "say" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            let t = |i: usize| args.text.get(i).cloned().unwrap_or_default();
            let rest = |from: usize| args.text.get(from..).unwrap_or_default().join(" ");
            // `say <peer> <text…>` is `intercom send <peer> <text…>`.
            let offset = usize::from(args.command != "say");
            let action = if args.command == "say" {
                "send".to_owned()
            } else {
                t(0)
            };
            let body = match action.as_str() {
                "" | "status" => json!({"action": "status"}),
                "list" => json!({"action": "list", "all": args.all || args.json}),
                "show" => json!({"action": "show", "id": t(offset)}),
                "send" | "say" => json!({"action": "send", "to": t(offset),
                                        "body": rest(offset + 1)}),
                "open" => {
                    // `open <peer> [turns] [text…]` — turns only when the
                    // word after the peer parses as a number.
                    let (turns, body_at) = match t(offset + 1).parse::<u64>() {
                        Ok(n) => (json!(n), offset + 2),
                        Err(_) => (Value::Null, offset + 1),
                    };
                    let mut o = json!({"action": "open", "peer": t(offset),
                                       "body": rest(body_at)});
                    if !turns.is_null() {
                        o["turns"] = turns;
                    }
                    o
                }
                "close" => json!({"action": "close", "id": t(offset),
                                  "body": rest(offset + 1)}),
                "retry" => json!({"action": "retry", "id": t(offset)}),
                _ => return Err(USAGE.to_owned()),
            };
            let reply = client::intercom(&url, token.as_deref(), &body)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        "node" => {
            let url = args.client_url()?;
            let doc = status::fetch(&url, token.as_deref())?;
            let node = doc.get("node_state").cloned().unwrap_or(Value::Null);
            println!(
                "{}",
                serde_json::to_string_pretty(&node).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        "task" => {
            use kamimusuhi_resident::client;
            let url = args.client_url()?;
            let t = |i: usize| args.text.get(i).cloned().unwrap_or_default();
            let reply = match args.text.first().map_or("list", String::as_str) {
                "list" => client::delegations(&url, token.as_deref(), &json!({"action": "list"}))?,
                "show" | "status" => client::task_record(&url, token.as_deref(), &t(1))?,
                "retry" => client::delegations(
                    &url,
                    token.as_deref(),
                    &json!({"action": "retry", "task_id": t(1)}),
                )?,
                "cancel" => client::delegations(
                    &url,
                    token.as_deref(),
                    &json!({"action": "cancel", "task_id": t(1)}),
                )?,
                "submit" => {
                    let task_type = t(1);
                    if task_type.is_empty() {
                        return Err("task submit needs a type".to_owned());
                    }
                    let mut body: Value = match t(2).as_str() {
                        "" => json!({}),
                        text => serde_json::from_str(text)
                            .map_err(|e| format!("payload is not JSON: {e}"))?,
                    };
                    if !body.is_object() {
                        return Err("task payload must be a JSON object".to_owned());
                    }
                    body["type"] = json!(task_type);
                    client::submit_task(&url, token.as_deref(), &body)?
                }
                _ => return Err(USAGE.to_owned()),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        "ask" => {
            let url = args.client_url()?;
            let text = args.text.join(" ");
            if text.trim().is_empty() {
                return Err("ask needs text".to_owned());
            }
            let body =
                json!({"model": args.model, "messages": [{"role": "user", "content": text}]});
            let mut headers = Vec::new();
            if let Some(t) = &token {
                headers.push(kamimusuhi_resource_http::Header {
                    name: "Authorization".to_owned(),
                    value: format!("Bearer {t}"),
                });
            }
            let endpoint = kamimusuhi_resource_http::Endpoint::parse(&url, "/v1/chat/completions")?;
            let response = kamimusuhi_resource_http::http::post_json(
                &endpoint,
                &body.to_string(),
                &headers,
                Duration::from_secs(600),
                &kamimusuhi_resource_http::TrustAnchors::Webpki,
            )
            .map_err(|e| probes::describe(&e))?;
            let value: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
            if !response.is_success() {
                return Err(format!(
                    "ask failed (HTTP {}); check status and the configured tier",
                    response.status
                ));
            }
            let answer = value
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or("model returned no text")?;
            if args.json {
                println!("{value}");
            } else {
                eprintln!("[route] {}", value["kamimusuhi_route"]);
                println!("{answer}");
            }
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(64)
        }
    }
}

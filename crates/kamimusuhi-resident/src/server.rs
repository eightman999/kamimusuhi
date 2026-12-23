//! Minimal HTTP/1.1 server (one thread per connection, `Connection: close`).
//!
//! Endpoints:
//! * `GET /health` — unauthenticated summary for peers and monitors.
//! * `GET /status` — full status (token unless loopback).
//! * `GET /metrics`, `GET /v1/usage`, `GET /v1/usage/history` — model usage
//!   without conversation bodies (same authentication as status).
//! * `GET /v1/models`, `POST /v1/chat/completions` — routing proxy
//!   (token unless loopback). `X-Kamimusuhi-Route: local` restricts routing
//!   to node-local tiers so the calling peer keeps its own fallback.
//! * `GET /`, `GET /dashboard`, `GET /admin` — the web app (static HTML,
//!   unauthenticated; API calls from it still need the token). `/` opens the
//!   personal AI workspace; `/dashboard` and `/admin` open the operator console.
//! * `GET|POST /v1/kamimusuhi/memory` — read-only memory report from the
//!   individual's store, for the dashboard (token unless loopback).
//! * `GET|POST /v1/kamimusuhi/self_notes` — the newest self-authored notes
//!   from the individual's note file, for the dashboard.
//!
//! All responses carry `Access-Control-Allow-Origin: *` and OPTIONS
//! preflights are answered before authentication, so the dashboard works
//! from another origin with an explicit bearer token. Only same-origin
//! browser requests qualify for the direct loopback exception.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use kamimusuhi_resource_http::http::TURN_HEADER;

use crate::probes::ROUTE_HEADER;
use crate::router::{self, AUTO_MODELS, RouteRequest};
use crate::state::Shared;
use crate::util::secret_eq;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 64;

/// The operator dashboard, embedded so the resident serves it with zero
/// deployment. The same file is what `wrangler pages deploy` publishes.
const DASHBOARD_HTML: &str = include_str!("../../../deploy/resident/dashboard/index.html");

const MIO_STUDIO: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/mio_assets.rs"));

/// Embedded Mio sprites and idle video (same paths as
/// `deploy/resident/dashboard/assets/` so Cloudflare Pages and the
/// single-binary resident serve identical URLs).
fn static_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/assets/mio-neutral.png" => Some((
            "image/png",
            include_bytes!("../../../deploy/resident/dashboard/assets/mio-neutral.png"),
        )),
        "/assets/mio-avatar.png" => Some((
            "image/png",
            include_bytes!("../../../deploy/resident/dashboard/assets/mio-avatar.png"),
        )),
        "/assets/mio-avatar-blink.png" => Some((
            "image/png",
            include_bytes!("../../../deploy/resident/dashboard/assets/mio-avatar-blink.png"),
        )),
        "/assets/mio-atlas.png" => Some((
            "image/png",
            include_bytes!("../../../deploy/resident/dashboard/assets/mio-atlas.png"),
        )),
        "/assets/mio-parallax.mp4" => Some((
            "video/mp4",
            include_bytes!("../../../deploy/resident/dashboard/assets/mio-parallax.mp4"),
        )),
        p if p.starts_with("/assets/mio/") => MIO_STUDIO
            .iter()
            .find(|(url, _, _)| *url == p)
            .map(|&(_, mime, bytes)| (mime, bytes)),
        _ => None,
    }
}

/// Convert a single inclusive HTTP byte range to a nonempty slice range.
fn byte_range(spec: &str, len: usize) -> Option<std::ops::Range<usize>> {
    let (first, last) = spec.split_once('-')?;
    let (start, end) = if first.is_empty() {
        (len.saturating_sub(last.parse().ok()?), len)
    } else {
        let end = if last.is_empty() {
            len
        } else {
            last.parse::<usize>().ok()?.saturating_add(1).min(len)
        };
        (first.parse().ok()?, end)
    };
    (start < end).then_some(start..end)
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn object(&self) -> Option<Value> {
        serde_json::from_slice::<Value>(&self.body)
            .ok()
            .filter(Value::is_object)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub fn serve(shared: &Arc<Shared>) -> std::io::Result<()> {
    let listener = TcpListener::bind(&shared.config.node.listen)?;
    serve_listener(shared, listener)
}

/// One admitted connection's slot in the `active` counter. Dropped when the
/// handler returns normally, when it panics, or when the thread could not be
/// spawned at all — any of which releases the slot. A leaked count would
/// eventually pin the server at `MAX_CONNECTIONS` and answer every new
/// connection `503 busy` forever.
struct ConnectionSlot {
    active: Arc<AtomicUsize>,
}

impl ConnectionSlot {
    /// Reserve a slot. Call only after the counter has been incremented.
    fn new(active: Arc<AtomicUsize>) -> Self {
        Self { active }
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Accept loop on an already-bound listener. Tests bind an ephemeral
/// port (`127.0.0.1:0`) and still get the real request path.
pub fn serve_listener(shared: &Arc<Shared>, listener: TcpListener) -> std::io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            let _ = respond(stream, 503, "application/json", br#"{"error":"busy"}"#, &[]);
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        // The slot decrements on drop: normal return, panic in `handle`, or a
        // failed spawn (the un-run closure drops its captures).
        let slot = ConnectionSlot::new(Arc::clone(&active));
        let shared = Arc::clone(shared);
        let _ = thread::Builder::new()
            .name("http".to_owned())
            .spawn(move || {
                let _slot = slot;
                handle(&shared, stream);
            });
    }
    Ok(())
}

fn read_request(stream: &TcpStream) -> Result<Request, (u16, &'static str)> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|_| (500, "clone"))?);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|_| (400, "read error"))?;
        if n == 0 {
            return Err((400, "unexpected eof"));
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEADER_BYTES {
            return Err((431, "headers too large"));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    let text = String::from_utf8(head).map_err(|_| (400, "non-utf8 header"))?;
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default().to_owned();
    let path = first.next().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map_or(Ok(0), |(_, v)| v.parse::<usize>())
        .map_err(|_| (400, "bad content-length"))?;
    if length > MAX_BODY_BYTES {
        return Err((413, "body too large"));
    }
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .map_err(|_| (400, "short body"))?;
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

fn respond(
    mut stream: TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    extra: &[(&str, String)],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        409 => "Conflict",
        404 => "Not Found",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    // Permissive CORS on every response: the bearer token still gates all
    // privileged endpoints, so a cross-origin page (the dashboard hosted
    // anywhere) can only read what the token it was given allows.
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn json_response(stream: TcpStream, status: u16, value: &Value, extra: &[(&str, String)]) {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let _ = respond(stream, status, "application/json", &body, extra);
}

fn invalid_object(stream: TcpStream) {
    json_response(stream, 400, &json!({"error":"JSON object required"}), &[]);
}

/// True when a request arrived via a local reverse proxy or tunnel
/// (e.g. `cloudflared`, nginx, Caddy). Even though the TCP peer is loopback,
/// the caller is remote and must present the bearer token.
fn is_proxied_request(request: &Request) -> bool {
    [
        "cf-connecting-ip",
        "cf-ray",
        "x-forwarded-for",
        "x-real-ip",
        "forwarded",
    ]
    .iter()
    .any(|name| request.header(name).is_some())
}

/// A browser on the same machine can be running a page from another site.
/// Restrict its implicit local access to this listener and a loopback host.
/// Native clients without browser headers continue to work as before.
fn local_browser_context(request: &Request, stream: &TcpStream) -> bool {
    let origin = request.header("origin");
    let site = request.header("sec-fetch-site");
    if origin.is_none() && site.is_none() && request.header("referer").is_none() {
        return true;
    }
    if site.is_some_and(|v| !matches!(v, "same-origin" | "none")) {
        return false;
    }
    let (Ok(local), Some(host)) = (stream.local_addr(), request.header("host")) else {
        return false;
    };
    let port = local.port();
    let is_local = [
        local.ip().to_string(),
        "localhost".to_owned(),
        "[::1]".to_owned(),
    ]
    .iter()
    .any(|name| {
        host.eq_ignore_ascii_case(&format!("{name}:{port}"))
            || (port == 80 && host.eq_ignore_ascii_case(name))
    });
    if !is_local {
        return false;
    }
    let expected = format!("http://{host}");
    origin.is_none_or(|v| v.eq_ignore_ascii_case(&expected))
        && request
            .header("referer")
            .is_none_or(|v| v.starts_with(&format!("{expected}/")))
}

fn authorized(shared: &Shared, stream: &TcpStream, request: &Request) -> bool {
    if stream.peer_addr().is_ok_and(|a| a.ip().is_loopback())
        && !is_proxied_request(request)
        && local_browser_context(request, stream)
    {
        return true;
    }
    token_presented(shared, request)
}

fn token_presented(shared: &Shared, request: &Request) -> bool {
    shared.token.as_ref().is_some_and(|token| {
        request
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|given| secret_eq(given.trim().as_bytes(), token.as_bytes()))
    })
}

fn handle(shared: &Shared, stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let request = match read_request(&stream) {
        Ok(r) => r,
        Err((status, message)) => {
            json_response(stream, status, &json!({"error": message}), &[]);
            return;
        }
    };
    let path = request.path.split('?').next().unwrap_or_default();
    match (request.method.as_str(), path) {
        // Browser preflight: cross-origin fetches carrying Authorization
        // (and Private Network Access fetches to a LAN/Tailnet address)
        // land here before any auth check.
        ("OPTIONS", _) => {
            let _ = respond(
                stream,
                204,
                "text/plain",
                b"",
                &[
                    ("Access-Control-Allow-Methods", "GET, POST, OPTIONS".into()),
                    (
                        "Access-Control-Allow-Headers",
                        "Authorization, Content-Type, X-Kamimusuhi-Route, X-Kamimusuhi-Turn, X-Kamimusuhi-Identity-Expected".into(),
                    ),
                    ("Access-Control-Allow-Private-Network", "true".into()),
                    ("Access-Control-Max-Age", "86400".into()),
                ],
            );
        }
        ("GET", "/health") => json_response(stream, 200, &shared.health(), &[]),
        // The web app (personal AI workspace at `/` + operator console at
        // `/dashboard` and `/admin`). Static HTML with no secrets; API calls
        // still require the bearer token.
        ("GET", "/")
        | ("GET", "/dashboard")
        | ("GET", "/dashboard/")
        | ("GET", "/admin")
        | ("GET", "/admin/") => {
            let _ = respond(
                stream,
                200,
                "text/html; charset=utf-8",
                DASHBOARD_HTML.as_bytes(),
                &[("Cache-Control", "no-store".into())],
            );
        }
        // The optional editable sculpture is local project data. It follows
        // the same access checks as /status, even though it lives beside UI assets.
        ("GET", p) if p != "/assets/mio/sculpt.gz" && static_asset(p).is_some() => {
            let (content_type, bytes) = static_asset(p).expect("checked is_some");
            // Studio scripts and their numbered atlases must update together.
            let cache = if p.starts_with("/assets/mio/") {
                "no-cache"
            } else {
                "public, max-age=86400"
            };
            let mut headers = vec![("Cache-Control", cache.into())];
            if content_type == "video/mp4" {
                headers.push(("Accept-Ranges", "bytes".into()));
                // Browsers probe MP4 support with bytes=0-1 before streaming.
                // Ignore unsupported units and multipart requests (full 200).
                if let Some((unit, spec)) = request.header("Range").and_then(|v| v.split_once('='))
                    && unit.eq_ignore_ascii_case("bytes")
                    && !spec.contains(',')
                {
                    let len = bytes.len();
                    let Some(range) = byte_range(spec, len) else {
                        let _ = respond(
                            stream,
                            416,
                            content_type,
                            &[],
                            &[("Content-Range", format!("bytes */{len}"))],
                        );
                        return;
                    };
                    headers.push((
                        "Content-Range",
                        format!("bytes {}-{}/{len}", range.start, range.end - 1),
                    ));
                    let _ = respond(stream, 206, content_type, &bytes[range], &headers);
                    return;
                }
            }
            let _ = respond(stream, 200, content_type, bytes, &headers);
        }
        ("GET", "/capabilities") => json_response(
            stream,
            200,
            &serde_json::to_value(crate::capabilities::doc(shared)).unwrap_or_default(),
            &[],
        ),
        _ if !authorized(shared, &stream, &request) => json_response(
            stream,
            401,
            &json!({"error": {"message": "bearer token required", "type": "unauthorized"}}),
            &[],
        ),
        ("GET", "/assets/mio/sculpt.gz") => {
            let headers = [("Cache-Control", "private, no-store".into())];
            if let Some((mime, data)) = static_asset("/assets/mio/sculpt.gz") {
                let _ = respond(stream, 200, mime, data, &headers);
            } else {
                let _ = respond(stream, 404, "application/octet-stream", &[], &headers);
            }
        }
        ("GET", "/v1/identity-context") => match crate::identity::context(shared) {
            Ok(context) => json_response(
                stream,
                200,
                &context,
                &[("Cache-Control", "no-store".into())],
            ),
            Err(reason) => json_response(stream, 503, &json!({"error":reason}), &[]),
        },
        ("GET", "/v1/identity") => match crate::identity::declaration(&shared.config) {
            Ok(declaration) => json_response(stream, 200, &declaration, &[]),
            Err(reason) => json_response(stream, 503, &json!({"error":reason}), &[]),
        },
        ("GET", "/status") => json_response(stream, 200, &shared.status(), &[]),
        ("GET", "/metrics") => {
            let body = shared.usage.prometheus();
            let _ = respond(
                stream,
                200,
                "text/plain; version=0.0.4; charset=utf-8",
                body.as_bytes(),
                &[("Cache-Control", "no-store".into())],
            );
        }
        ("GET", "/v1/usage") => json_response(
            stream,
            200,
            &shared.usage.snapshot(),
            &[("Cache-Control", "no-store".into())],
        ),
        ("GET", "/v1/usage/history") => match usage_query(&request.path) {
            Ok((limit, since)) => json_response(
                stream,
                200,
                &shared.usage.history(limit, Some(since)),
                &[("Cache-Control", "no-store".into())],
            ),
            Err(message) => json_response(stream, 400, &json!({"error": message}), &[]),
        },
        ("GET", "/v1/tasks") => {
            let (status, reply) =
                crate::tasks::handle(shared, &json!({"action": "list"}), "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/tasks") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::tasks::handle(shared, &body, "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/approvals") => {
            let list: Vec<Value> = shared
                .approvals
                .list(false)
                .iter()
                .rev()
                .take(50)
                .map(|a| a.view())
                .collect();
            json_response(stream, 200, &json!({"approvals": list}), &[]);
        }
        ("POST", "/v1/approvals/decide") => {
            // Always token-authenticated, even from loopback: a local process
            // (such as a browser driven by a tool) must not be able to approve.
            if !token_presented(shared, &request) {
                json_response(
                    stream,
                    401,
                    &json!({"error": "approval requires the node token"}),
                    &[],
                );
                return;
            }
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::approvals::decide(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/models") => models(shared, stream, &request),
        ("POST", "/v1/chat/completions") => chat(shared, stream, &request),
        ("POST", "/v1/kamimusuhi/talk") => talk(shared, stream, &request),
        ("POST", "/v1/kamimusuhi/history") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::dialogue::history(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/kamimusuhi/memory") => {
            let (status, reply) = crate::memory::memory(shared, &json!({}));
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/kamimusuhi/memory") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::memory::memory(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/kamimusuhi/self_notes") => {
            let (status, reply) = crate::self_notes::self_notes(shared, &json!({}));
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/kamimusuhi/self_notes") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::self_notes::self_notes(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/tools") => json_response(stream, 200, &crate::tools::list(shared), &[]),
        ("POST", "/v1/tools/list") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let local_only = body["local_only"].as_bool().unwrap_or(false);
            json_response(
                stream,
                200,
                &crate::tools::list_with(shared, local_only),
                &[],
            );
        }
        ("POST", "/v1/tools/call") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let turn = shared.turn_for(request.header(TURN_HEADER));
            let (status, reply) = crate::tools::call(shared, &body, turn.as_deref());
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/commitments") => {
            let (status, reply) =
                crate::commitments::handle(shared, &json!({"action": "list"}), "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/commitments") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::commitments::handle(shared, &body, "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/agents") => {
            let (status, reply, _) = crate::task_orchestrator::handle_or_forward(
                shared,
                &json!({"action": "health"}),
                "operator",
            );
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/agents") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply, _) =
                crate::task_orchestrator::handle_or_forward(shared, &body, "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/intercom") => {
            let (status, reply) =
                crate::intercom::handle(shared, &json!({"action": "status"}), "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/intercom") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            // A body carrying `from`/`to` is a peer envelope; anything else
            // is an operator action (see intercom::handle).
            let (status, reply) = crate::intercom::handle(shared, &body, "operator");
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/library") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::library::handle(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        // Typed node tasks: the light/heavy delegation protocol. See
        // delegation.rs and docs/light-heavy-node-architecture.md.
        ("POST", "/task") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::delegation::submit(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", p) if p.starts_with("/task/") => {
            let task_id = &p["/task/".len()..];
            if !kamimusuhi_node::valid_id(task_id) {
                json_response(stream, 400, &json!({"error": "invalid_task_id"}), &[]);
                return;
            }
            let (status, reply) = crate::delegation::show(shared, task_id);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/delegations") => {
            let (status, reply) = crate::delegation::handle(shared, &json!({"action": "list"}));
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/delegations") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::delegation::handle(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/social") => {
            let (status, reply) = crate::social::handle(shared, &json!({"action": "status"}));
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/social") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::social::handle(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/social/outbox") => {
            let (status, reply) = crate::social::handle(shared, &json!({"action": "outbox"}));
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/social/verify") => {
            let Some(mut body) = request.object() else {
                return invalid_object(stream);
            };
            if body.get("action").is_some_and(|v| v != "verify") {
                return json_response(
                    stream,
                    400,
                    &json!({"error":"action does not match path"}),
                    &[],
                );
            }
            body["action"] = json!("verify");
            let (status, reply) = crate::social::handle(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("POST", "/v1/social/delete") => {
            let Some(mut body) = request.object() else {
                return invalid_object(stream);
            };
            if body.get("action").is_some_and(|v| v != "delete") {
                return json_response(
                    stream,
                    400,
                    &json!({"error":"action does not match path"}),
                    &[],
                );
            }
            body["action"] = json!("delete");
            let (status, reply) = crate::social::handle(shared, &body);
            json_response(stream, status, &reply, &[]);
        }
        ("GET", "/v1/feed") => {
            let (status, reply) = crate::feed::handle(shared, &json!({"action": "list"}));
            json_response(
                stream,
                status,
                &reply,
                &[("Cache-Control", "no-store".into())],
            );
        }
        ("POST", "/v1/feed") => {
            let Some(body) = request.object() else {
                return invalid_object(stream);
            };
            let (status, reply) = crate::feed::handle(shared, &body);
            json_response(
                stream,
                status,
                &reply,
                &[("Cache-Control", "no-store".into())],
            );
        }
        _ => json_response(stream, 404, &json!({"error": "not found"}), &[]),
    }
}

fn local_only(request: &Request) -> bool {
    request
        .header(ROUTE_HEADER)
        .is_some_and(|v| v.eq_ignore_ascii_case("local"))
}

fn usage_query(path: &str) -> Result<(usize, u64), &'static str> {
    let mut limit = 100;
    let mut since = 0;
    if let Some((_, query)) = path.split_once('?') {
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (key, value) = pair.split_once('=').ok_or("expected key=value")?;
            match key {
                "limit" => {
                    limit = value
                        .parse()
                        .map_err(|_| "limit must be an integer from 1 to 1000")?;
                    if !(1..=1000).contains(&limit) {
                        return Err("limit must be an integer from 1 to 1000");
                    }
                }
                "since" => since = value.parse().map_err(|_| "since must be Unix seconds")?,
                _ => return Err("unknown usage query parameter"),
            }
        }
    }
    Ok((limit, since))
}

fn models(shared: &Shared, stream: TcpStream, request: &Request) {
    let local = local_only(request);
    let mut data = Vec::new();
    for tier in &shared.config.tiers {
        if local && !tier.node_local {
            continue;
        }
        if shared.tier_healthy(&tier.name) {
            data.push(
                json!({"id": tier.name, "object": "model", "owned_by": "kamimusuhi",
                             "backend_model": tier.model}),
            );
        }
    }
    if data.is_empty() {
        // A peer probing us must see "down" when no local tier can serve.
        json_response(
            stream,
            503,
            &json!({"error": {"message": "no healthy tier", "type": "service_unavailable"}}),
            &[],
        );
        return;
    }
    if !local {
        for name in AUTO_MODELS {
            data.insert(
                0,
                json!({"id": name, "object": "model", "owned_by": "kamimusuhi"}),
            );
        }
    }
    json_response(stream, 200, &json!({"object": "list", "data": data}), &[]);
}

fn chat(shared: &Shared, stream: TcpStream, request: &Request) {
    if !crate::identity::matches_pin(shared, request.header(crate::identity::HEADER)) {
        json_response(
            stream,
            409,
            &json!({"error":{"message":"IDENTITY_ROUTE_CHANGED","type":"identity_review_required"}}),
            &[],
        );
        return;
    }
    shared.requests.fetch_add(1, Ordering::Relaxed);
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        json_response(
            stream,
            400,
            &json!({"error": {"message": "body is not JSON"}}),
            &[],
        );
        return;
    };
    if request.header(crate::identity::HEADER).is_some()
        && body
            .get("kamimusuhi_identity_pins")
            .is_none_or(|pins| crate::identity::supplied_pins(pins).is_err())
    {
        json_response(
            stream,
            409,
            &json!({"error":{"message":"IDENTITY_ROUTE_CONTEXT_REQUIRED","type":"identity_review_required"}}),
            &[],
        );
        return;
    }
    if !body.get("messages").is_some_and(Value::is_array) {
        json_response(
            stream,
            400,
            &json!({"error": {"message": "messages[] required"}}),
            &[],
        );
        return;
    }
    let wants_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let turn = shared.turn_for(request.header(TURN_HEADER));
    // Only a directly connected, explicitly attributed local worker can
    // identify a generation candidate. Legacy guesses never carry grades.
    let stage = request
        .header(kamimusuhi_resource_http::http::STAGE_HEADER)
        .filter(|s| {
            turn.is_some()
                && request.header(TURN_HEADER).is_some()
                && stream.peer_addr().is_ok_and(|a| a.ip().is_loopback())
                && !is_proxied_request(request)
                && kamimusuhi_resource_http::http::valid_stage(s)
        });
    let route_request = RouteRequest {
        body,
        local_only: local_only(request),
    };
    let routed = if matches!(stage, Some("decision" | "evaluation")) {
        router::route_decision(shared, &route_request)
    } else {
        router::route(shared, &route_request)
    };
    if let (Some(turn), Some(event)) = (turn, routed.event.clone()) {
        shared.record_turn_route(&turn, event, stage, &routed.body);
    }
    let extra = vec![(
        "X-Kamimusuhi-Tier",
        routed.tier.clone().unwrap_or_else(|| "none".to_owned()),
    )];
    if wants_stream && routed.status == 200 {
        let sse = router::to_sse(&routed.body);
        let _ = respond(stream, 200, "text/event-stream", sse.as_bytes(), &extra);
    } else {
        json_response(stream, routed.status, &routed.body, &extra);
    }
}

fn talk(shared: &Shared, stream: TcpStream, request: &Request) {
    let Some(config) = &shared.config.dialogue else {
        json_response(
            stream,
            404,
            &json!({"error": "dialogue is served by the continuity node"}),
            &[],
        );
        return;
    };
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        json_response(stream, 400, &json!({"error": "body is not JSON"}), &[]);
        return;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let (status, reply) = crate::dialogue::talk(shared, config, &body);
    json_response(stream, status, &reply, &[]);
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn identity_mismatch_rejects_before_routing_or_counting_model_calls() {
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .unwrap();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").unwrap();
        let shared = Arc::new(Shared::new(config, spool, 1, None));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let s = Arc::clone(&shared);
        let worker = thread::spawn(move || handle(&s, listener.accept().unwrap().0));
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let body = r#"{"model":"kamimusuhi","messages":[]}"#;
        write!(client, "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\n{}: {}\r\nContent-Length: {}\r\n\r\n{}",
            crate::identity::HEADER, "0".repeat(64), body.len(), body).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 409"), "{response}");
        assert!(response.contains("IDENTITY_ROUTE_CHANGED"), "{response}");
        assert_eq!(shared.requests.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn history_query_is_bounded_and_rejects_invalid_filters() {
        assert_eq!(usage_query("/v1/usage/history"), Ok((100, 0)));
        assert_eq!(
            usage_query("/v1/usage/history?limit=5&since=123"),
            Ok((5, 123))
        );
        for query in [
            "limit=0",
            "limit=1001",
            "limit=-1",
            "since=no",
            "since=-1",
            "model=x",
            "limit",
        ] {
            assert!(usage_query(&format!("/v1/usage/history?{query}")).is_err());
        }
    }

    #[test]
    fn model_calls_are_attributed_to_the_turn_that_made_them() {
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .unwrap();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").unwrap();
        let shared = Arc::new(Shared::new(config, spool, 1, None));
        shared.begin_turn("t-a");
        shared.begin_turn("t-b");
        // Concurrent turns: an unlabelled call is not guessed.
        assert_eq!(shared.turn_for(None), None);
        assert_eq!(shared.turn_for(Some("t-z")), None);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let s = Arc::clone(&shared);
        let worker = thread::spawn(move || handle(&s, listener.accept().unwrap().0));
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let body = r#"{"model":"kamimusuhi","messages":[{"role":"user","content":"hi"}]}"#;
        write!(
            client,
            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\n{TURN_HEADER}: t-b\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();

        assert!(shared.end_turn("t-b").is_some(), "{response}");
        assert!(shared.end_turn("t-a").is_none());
        // With a single turn left running, an unlabelled call belongs to it.
        shared.begin_turn("t-c");
        assert_eq!(shared.turn_for(None).as_deref(), Some("t-c"));
    }

    #[test]
    fn usage_endpoints_serve_real_http_without_upstream_calls() {
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .unwrap();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").unwrap();
        let shared = Arc::new(Shared::new(config, spool, 1, None));
        for (path, status, content_type, needle) in [
            (
                "/metrics",
                "200 OK",
                "text/plain",
                "kamimusuhi_usage_persistence_healthy",
            ),
            (
                "/v1/usage",
                "200 OK",
                "application/json",
                "persistence_healthy",
            ),
            (
                "/v1/usage/history?limit=5&since=0",
                "200 OK",
                "application/json",
                "records",
            ),
            (
                "/v1/usage/history?limit=1001",
                "400 Bad Request",
                "application/json",
                "limit must",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let s = Arc::clone(&shared);
            let worker = thread::spawn(move || handle(&s, listener.accept().unwrap().0));
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write!(client, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            worker.join().unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status}")),
                "{response}"
            );
            assert!(response.contains(content_type));
            assert!(response.contains(needle));
            if status == "200 OK" {
                assert!(response.contains("Cache-Control: no-store"));
            }
        }
    }

    #[test]
    fn dashboard_and_cors_preflight_are_answered_before_auth() {
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .unwrap();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").unwrap();
        // A token is configured: the dashboard page itself is still public,
        // and the preflight must never demand credentials.
        let shared = Arc::new(Shared::new(config, spool, 1, Some("tok".into())));
        for (request, status, needles) in [
            (
                "OPTIONS /v1/tasks HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "204 No Content",
                vec![
                    "Access-Control-Allow-Headers",
                    "Access-Control-Allow-Private-Network",
                ],
            ),
            (
                "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "200 OK",
                vec!["text/html", "Access-Control-Allow-Origin: *", "kamimusuhi"],
            ),
            (
                "GET /dashboard HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "200 OK",
                vec!["text/html"],
            ),
            (
                "GET /admin HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "200 OK",
                vec!["text/html", "kamimusuhi"],
            ),
            (
                // Loopback bypasses auth, so this is 200 — the point is the
                // CORS header rides on ordinary JSON API responses too.
                "GET /v1/tasks HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "200 OK",
                vec!["Access-Control-Allow-Origin: *", "\"tasks\""],
            ),
            (
                "POST /v1/tasks HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\n{",
                "400 Bad Request",
                vec!["JSON object required"],
            ),
            (
                "POST /v1/kamimusuhi/memory HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n[]",
                "400 Bad Request",
                vec!["JSON object required"],
            ),
            (
                "POST /v1/social/verify HTTP/1.1\r\nHost: localhost\r\nContent-Length: 19\r\n\r\n{\"action\":\"delete\"}",
                "400 Bad Request",
                vec!["action does not match path"],
            ),
            (
                "GET /v1/feed HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "200 OK",
                vec![
                    "Access-Control-Allow-Origin: *",
                    "Getting started",
                    "next_scheduled",
                ],
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let s = Arc::clone(&shared);
            let worker = thread::spawn(move || handle(&s, listener.accept().unwrap().0));
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            client.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            worker.join().unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status}")),
                "{request} → {response}"
            );
            for needle in needles {
                assert!(response.contains(needle), "{request} → {response}");
            }
        }
    }

    fn get_asset(path: &str, extra: &str) -> (String, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .unwrap();
        let spool = crate::spool::Spool::new(dir.path().join("spool"), "test").unwrap();
        let shared = Arc::new(Shared::new(config, spool, 1, Some("tok".into())));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let s = Arc::clone(&shared);
        let worker = thread::spawn(move || handle(&s, listener.accept().unwrap().0));
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 203.0.113.9\r\n{extra}\r\n"
        );
        client.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        client.read_to_end(&mut raw).unwrap();
        worker.join().unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("http header separator");
        let head = String::from_utf8_lossy(&raw[..split]);
        let body = &raw[split + 4..];
        (head.into_owned(), body.to_vec())
    }

    #[test]
    fn mio_sculpt_requires_authorization_for_proxied_requests() {
        let path = "/assets/mio/sculpt.gz";
        let (head, body) = get_asset(path, "");
        assert!(head.starts_with("HTTP/1.1 401 "));
        assert!(!body.starts_with(&[0x1f, 0x8b]));
        let (head, body) = get_asset(path, "Authorization: Bearer tok\r\n");
        if let Some((mime, data)) = static_asset(path) {
            assert_eq!(mime, "application/gzip");
            assert!(head.starts_with("HTTP/1.1 200 "));
            assert!(head.contains("Cache-Control: private, no-store"));
            assert!(body.starts_with(&[0x1f, 0x8b]));
            assert_eq!(body, data);
        } else {
            assert!(head.starts_with("HTTP/1.1 404 "));
        }
    }

    #[test]
    fn mio_studio_rejects_unknown_and_nested_paths() {
        for path in [
            "/assets/mio/",
            "/assets/mio/../mio-avatar.png",
            "/assets/mio/%2e%2e%2fmio-avatar.png",
            "/assets/mio/nested/studio.js",
            "/assets/mio/.hidden.js",
            "/assets/mio/actor.js.bak",
            "/assets/mio/ACTOR.js",
            "/assets/mio/atlas-00.png",
            "/assets/mio/no-such-asset.js",
        ] {
            assert!(static_asset(path).is_none(), "{path}");
        }
    }

    #[test]
    fn mio_studio_serves_scripts_and_atlases_before_auth() {
        for (name, mime) in [
            ("humanoit.js", "text/javascript"),
            ("humanoit.css", "text/css"),
            ("portrait.webp", "image/webp"),
            ("studio.html", "text/html"),
            ("studio.css", "text/css"),
            ("studio.js", "text/javascript"),
            ("actor.js", "text/javascript"),
            ("rig.js", "text/javascript"),
            ("atlas-00.webp", "image/webp"),
        ] {
            let path = format!("/assets/mio/{name}");
            let (head, body) = get_asset(&path, "");
            assert!(head.starts_with("HTTP/1.1 200 OK"), "{path}: {head}");
            assert!(head.contains(&format!("Content-Type: {mime}")), "{path}");
            assert!(head.contains("Cache-Control: no-cache"), "{path}");
            assert!(!body.is_empty(), "{path}");
        }
        for &(path, mime, bytes) in MIO_STUDIO {
            if path.ends_with(".webp") {
                assert_eq!(mime, "image/webp");
                assert!(
                    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn mio_video_serves_full_and_single_ranges_before_auth() {
        let path = "/assets/mio-parallax.mp4";
        let (head, movie) = get_asset(path, "");
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("Content-Type: video/mp4"));
        assert!(head.contains("Accept-Ranges: bytes"));
        assert_eq!(&movie[4..8], b"ftyp");
        let len = movie.len();
        for (spec, expected) in [
            ("0-1".to_owned(), 0..2),
            ("-8".to_owned(), len - 8..len),
            (format!("{}-", len - 4), len - 4..len),
            (format!("{}-{len}", len - 3), len - 3..len),
        ] {
            let (head, body) = get_asset(path, &format!("Range: bytes={spec}\r\n"));
            assert!(head.starts_with("HTTP/1.1 206 Partial Content"));
            assert!(head.contains(&format!("Content-Length: {}\r\n", expected.len())));
            assert!(head.contains(&format!(
                "Content-Range: bytes {}-{}/{len}",
                expected.start,
                expected.end - 1
            )));
            assert_eq!(body.as_slice(), &movie[expected]);
        }
        for spec in [format!("{len}-"), "5-3".to_owned(), "-0".to_owned()] {
            let (head, body) = get_asset(path, &format!("Range: bytes={spec}\r\n"));
            assert!(head.starts_with("HTTP/1.1 416 Range Not Satisfiable"));
            assert!(head.contains(&format!("Content-Range: bytes */{len}")));
            assert!(body.is_empty());
        }
    }

    #[test]
    fn mio_sprite_assets_serve_png_before_auth() {
        for path in [
            "/assets/mio-neutral.png",
            "/assets/mio-avatar.png",
            "/assets/mio-avatar-blink.png",
            "/assets/mio-atlas.png",
        ] {
            let (head, body) = get_asset(path, "");
            assert!(head.contains("200 OK"), "{path}: {head}");
            assert!(head.contains("Content-Type: image/png"), "{path}: {head}");
            assert!(
                body.starts_with(b"\x89PNG\r\n\x1a\n") && body.len() > 1000,
                "{path}: invalid png"
            );
        }
    }
}

/// Wave 2 invariants: proxied requests always need the bearer token, and the
/// `active` connection slot is released on every exit path.
#[cfg(test)]
mod wave2_pbt {
    use super::*;
    use crate::config::Config;
    use crate::spool::Spool;
    use proptest::prelude::*;
    use std::net::TcpListener;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const PROXY_HEADERS: [&str; 5] = [
        "cf-connecting-ip",
        "cf-ray",
        "x-forwarded-for",
        "x-real-ip",
        "forwarded",
    ];

    fn with_case(name: &str, upper: &[bool]) -> String {
        name.chars()
            .enumerate()
            .map(|(i, c)| {
                if upper.get(i).copied().unwrap_or(false) {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect()
    }

    fn shared_with_token() -> (Shared, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config: Config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
        }))
        .expect("config");
        let spool = Spool::new(dir.path().join("spool"), "test").expect("spool");
        (Shared::new(config, spool, 1, Some("tok".into())), dir)
    }

    /// Server-side end of a real loopback connection (peer is 127.0.0.1).
    fn loopback_stream() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let client = TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        (server, client)
    }

    fn request(headers: Vec<(String, String)>) -> Request {
        Request {
            method: "GET".to_owned(),
            path: "/v1/tasks".to_owned(),
            headers,
            body: Vec::new(),
        }
    }

    #[test]
    fn direct_browser_access_is_bound_to_the_actual_loopback_origin() {
        let (shared, _dir) = shared_with_token();
        let (stream, _client) = loopback_stream();
        let host = stream.local_addr().unwrap().to_string();
        let origin = format!("http://{host}");
        for (authority, page, site, allowed) in [
            (&host[..], &origin[..], "same-origin", true),
            (&host, "null", "cross-site", false),
            (&host, "http://127.0.0.1:1", "same-site", false),
            (&host, "https://example.invalid", "cross-site", false),
            (
                "example.invalid",
                "http://example.invalid",
                "same-origin",
                false,
            ),
        ] {
            let mut r = request(vec![
                ("Host".to_owned(), authority.to_owned()),
                ("Origin".to_owned(), page.to_owned()),
                ("Sec-Fetch-Site".to_owned(), site.to_owned()),
            ]);
            assert_eq!(authorized(&shared, &stream, &r), allowed);
            r.headers
                .push(("Authorization".to_owned(), "Bearer tok".to_owned()));
            assert!(authorized(&shared, &stream, &r));
        }
        for (header, value) in [
            ("Origin", "null"),
            ("Sec-Fetch-Site", "cross-site"),
            ("Referer", "http://example.invalid/"),
        ] {
            let r = request(vec![
                ("Host".to_owned(), host.clone()),
                (header.to_owned(), value.to_owned()),
            ]);
            assert!(!authorized(&shared, &stream, &r));
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn proxy_header_forces_bearer_auth_even_on_loopback(
            index in 0usize..PROXY_HEADERS.len(),
            upper in proptest::collection::vec(any::<bool>(), 0..24),
            value in "[ -~]{0,40}",
        ) {
            let (shared, _dir) = shared_with_token();
            let (stream, _client) = loopback_stream();
            let name = with_case(PROXY_HEADERS[index], &upper);
            let proxied = request(vec![(name.clone(), value.clone())]);
            prop_assert!(is_proxied_request(&proxied), "{name} not detected");
            prop_assert!(!authorized(&shared, &stream, &proxied));
            // A correct bearer still passes, so the header only raises the bar.
            let with_token = request(vec![
                (name, value),
                ("Authorization".to_owned(), "Bearer tok".to_owned()),
            ]);
            prop_assert!(authorized(&shared, &stream, &with_token));
        }

        #[test]
        fn plain_loopback_without_proxy_headers_needs_no_token(
            upper in proptest::collection::vec(any::<bool>(), 0..24),
            value in "[ -~]{0,40}",
        ) {
            let (shared, _dir) = shared_with_token();
            let (stream, _client) = loopback_stream();
            // An unrelated header must not count as a proxy marker.
            let plain = request(vec![(with_case("x-request-id", &upper), value)]);
            prop_assert!(!is_proxied_request(&plain));
            prop_assert!(authorized(&shared, &stream, &plain));
        }

    }

    proptest! {
        // Fewer cases: each panic case prints a panic message to stderr.
        #![proptest_config(ProptestConfig::with_cases(24))]

        #[test]
        fn connection_slots_release_on_normal_return_panic_and_unspawned_drop(
            outcomes in proptest::collection::vec(0u8..3, 1..16),
        ) {
            let active = Arc::new(AtomicUsize::new(0));
            for outcome in outcomes {
                active.fetch_add(1, Ordering::SeqCst);
                let slot = ConnectionSlot::new(Arc::clone(&active));
                match outcome {
                    // Normal handler return.
                    0 => {
                        let _slot = slot;
                    }
                    // Handler panic: the slot unwinds with the thread.
                    1 => {
                        let _ = catch_unwind(AssertUnwindSafe(move || {
                            let _slot = slot;
                            panic!("handler panic");
                        }));
                    }
                    // thread::Builder::spawn failure: the closure is dropped
                    // without running, dropping its captured slot.
                    _ => {
                        let closure = move || {
                            let _slot = slot;
                        };
                        drop(closure);
                    }
                }
                prop_assert!(active.load(Ordering::SeqCst) < MAX_CONNECTIONS);
            }
            prop_assert_eq!(active.load(Ordering::SeqCst), 0);
        }
    }
}

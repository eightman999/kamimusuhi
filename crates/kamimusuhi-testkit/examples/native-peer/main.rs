//! Test-only peers. Tests use the same child-process protocol as a real backend.
#[cfg(unix)]
mod provider;
mod rpc;
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
};
type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
fn send(frame: &Value) -> Result {
    let mut out = io::stdout().lock();
    writeln!(out, "{frame}")?;
    Ok(out.flush()?)
}
fn main() -> Result {
    let args: Vec<_> = env::args().skip(1).collect();
    let mode = args.first().ok_or("missing fixture selection")?.as_str();
    match mode {
        "mcp" => rpc::mcp(&args[1..]),
        "acp" => rpc::acp(),
        "listen" => {
            let listener = std::net::TcpListener::bind(("127.0.0.1", args[1].parse::<u16>()?))?;
            for connection in listener.incoming() {
                drop(connection?)
            }
            Ok(())
        }
        "organ" => {
            let request: Value = serde_json::from_reader(io::stdin().lock())?;
            let n = request["state"]["n"].as_u64().unwrap_or(0) + 1;
            send(
                &json!({"payload":{"n":n},"state":{"n":n},"ttl_ms":1000,"evidence_refs":["forged"]}),
            )
        }
        "marker" => Ok(fs::File::create_new(&args[1]).map(drop)?),
        #[cfg(unix)]
        "provider-worker" if args.len() == 1 => provider::audit_cli(),
        #[cfg(unix)]
        "provider" => provider::scenario(&args[1..]),
        #[cfg(unix)]
        "descendant" => provider::hang(&args[1], &args[2], "descendant"),
        _ => Err("unexpected test peer invocation".into()),
    }
}

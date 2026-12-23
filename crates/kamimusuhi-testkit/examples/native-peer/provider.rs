//! Provider isolation tests must exercise blocking stdin, full pipes, live
//! descendants and ignoring SIGTERM. All peers are contained by the parent's
//! process group and an independent test watchdog.
use super::*;
use std::{
    io::{BufRead, Read},
    process::{self, Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

fn log(path: &str, v: Value) -> Result {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    Ok(file.write_all(format!("{v}\n").as_bytes())?)
}
fn frame() -> Result<(Vec<u8>, Value)> {
    let mut buf = vec![];
    io::stdin()
        .lock()
        .take(1024 * 1024 + 1)
        .read_until(b'\n', &mut buf)?;
    let v = serde_json::from_slice(&buf)?;
    Ok((buf, v))
}
fn delegate(worker: &str, raw: &[u8], mock: bool) -> Result<process::Output> {
    let mut cmd = Command::new(worker);
    if mock {
        cmd.env_remove("TYPESAFE_API_KEY")
            .env("KAMIMUSUHI_LLM_PROVIDER", "mock");
    }
    let mut child = cmd
        .arg("provider-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().ok_or("stdin")?.write_all(raw)?;
    Ok(child.wait_with_output()?)
}
fn reply(output: process::Output) -> Result {
    io::stdout().write_all(&output.stdout)?;
    io::stdout().flush()?;
    process::exit(output.status.code().unwrap_or(1))
}
pub fn audit_cli() -> Result {
    let (raw, input) = frame()?;
    let mut entry = json!({"operation":input["operation"]});
    if input["operation"] == "language" {
        let persona = &input["request"]["persona_input"];
        entry["persona_input_present"] = json!(persona.is_object());
        entry["has_current_input"] = json!(persona["input"]["text"] == "こんにちは");
    }
    log(&env::var("KAMIMUSUHI_CLI_AUDIT")?, entry)?;
    reply(delegate(
        &env::var("KAMIMUSUHI_CLI_REAL_WORKER")?,
        &raw,
        false,
    )?)
}
pub fn hang(audit: &str, mode: &str, kind: &str) -> Result {
    signal_hook::flag::register(
        signal_hook::consts::SIGTERM,
        Arc::new(AtomicBool::new(false)),
    )?;
    log(audit, json!({"pid":process::id(),"kind":kind,"mode":mode}))?;
    loop {
        thread::sleep(Duration::from_secs(3600))
    }
}
pub fn scenario(args: &[String]) -> Result {
    let [mode, audit, worker] = args else {
        return Err("fixture arguments".into());
    };
    let start = Instant::now();
    let pid = process::id();
    let trace = |stage: &str, size: usize| {
        log(
            &format!("{audit}.trace"),
            json!({"pid":pid,"mode":mode,"stage":stage,"size":size,"at":start.elapsed().as_secs_f64()}),
        )
    };
    log(audit, json!({"pid":pid,"mode":mode,"kind":"root"}))?;
    if mode == "never-read" {
        return hang(audit, mode, "entered-hang");
    }
    let (raw, mut input) = frame()?;
    trace("received", raw.len())?;
    let probe = || send(&json!({"probe":"usable"}));
    match mode.as_str() {
        "probe" => return probe(),
        "flood" => {
            io::stdout().write_all(&vec![b'X'; 2 * 1024 * 1024])?;
            io::stdout().flush()?;
            return hang(audit, mode, "entered-hang");
        }
        "descendant" | "held-stdout" => {
            // Deliberately leave stdout inherited and open. The test verifies
            // that the process-group owner reaps this child even on timeout.
            let mut child = Command::new(env::current_exe()?)
                .args(["descendant", audit, mode])
                .spawn()?;
            thread::sleep(Duration::from_millis(25));
            if child.try_wait()?.is_some() {
                return Err("descendant exited early".into());
            }
            if mode == "held-stdout" {
                return probe();
            }
            return hang(audit, mode, "entered-hang");
        }
        "healthy" => thread::sleep(Duration::from_millis(25)),
        _ => {}
    }
    let op = input["operation"].as_str().unwrap_or_default();
    let guidance = &input["request"]["persona_input"]["envelope"]["response_guidance"];
    let repairing = match guidance {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_u64() != Some(0),
    };
    if mode == "hang" || *mode == format!("hang-{op}") || mode == "hang-repair" && repairing {
        return hang(audit, mode, "entered-hang");
    }
    if op != "language" {
        input["config"] = json!({"backend":"rule_based"});
    }
    trace("delegate", 0)?;
    let output = delegate(worker, format!("{input}\n").as_bytes(), true)?;
    trace("complete", output.stdout.len())?;
    reply(output)
}

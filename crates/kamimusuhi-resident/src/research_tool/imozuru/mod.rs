//! Native adapter for the resident's bounded imozuru actions. The configured
//! skill is data (guide and references), never executable code. Research
//! sources and reports are immutable and failed acquisitions remain distinct.
use super::{MAX_IMOZURU_OUTPUT_BYTES, clip_utf8, fail, resolve_topic_dir, valid_slug};
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use url::Url;

mod chain;
mod documents;
mod feed;
mod net;
mod reports;
#[cfg(test)]
mod tests;
mod watch;

const MAX_SOURCE: u64 = 24 * 1024 * 1024;
const MAX_TEXT: u64 = 4 * 1024 * 1024;

struct Document {
    url: Url,
    mime: String,
    bytes: Vec<u8>,
}
trait Fetch {
    fn get(&mut self, url: Url) -> Result<Document>;
}
fn field<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .with_context(|| format!("missing or unsafe {key}"))
}
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
pub(super) fn folder(path: &Path) -> Result<()> {
    ensure!(!path.is_symlink(), "refusing linked research directory");
    fs::create_dir_all(path)?;
    ensure!(
        path.is_dir() && !path.is_symlink(),
        "not a research directory"
    );
    Ok(())
}
fn ensure_safe_file(path: &Path) -> Result<()> {
    ensure!(!path.is_symlink(), "refusing linked file");
    if path.try_exists()? {
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "expected a regular file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(meta.nlink() == 1, "refusing multiply linked file");
        }
    }
    Ok(())
}
fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    ensure_safe_file(path)?;
    let f = fs::File::open(path)?;
    ensure!(f.metadata()?.len() <= limit, "input too large");
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 <= limit, "input too large");
    Ok(buf)
}
pub(super) fn text(path: &Path) -> Result<String> {
    Ok(String::from_utf8(read(path, MAX_TEXT)?)?)
}
fn optional_text(path: &Path) -> Result<String> {
    ensure_safe_file(path)?;
    if path.try_exists()? {
        text(path)
    } else {
        Ok(String::new())
    }
}
fn append(path: &Path, line: &str) -> Result<()> {
    ensure_safe_file(path)?;
    ensure!(!line.contains(['\r', '\n']), "invalid log row");
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.try_lock()?;
    f.write_all(format!("{line}\n").as_bytes())?;
    f.sync_data()?;
    Ok(())
}
pub(super) fn put(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    ensure_safe_file(path)?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("parent")?)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}
fn fresh(dir: &Path, name: &str, ext: &str) -> Result<PathBuf> {
    ensure!(
        valid_slug(name) && !name.starts_with('.') && !name.chars().any(char::is_control),
        "invalid source name"
    );
    for i in 1..=1000 {
        let stem = if i == 1 {
            name.to_string()
        } else {
            format!("{name}-{i}")
        };
        let path = dir.join(format!("{stem}.{ext}"));
        if !path.try_exists()? && !path.is_symlink() {
            return Ok(path);
        }
    }
    bail!("no unused filename")
}
struct TopicLock(fs::File);
impl Drop for TopicLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn acquire(topic: &Path) -> Result<TopicLock> {
    folder(topic)?;
    let file = topic.join(".native-research.lock");
    ensure_safe_file(&file)?;
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(file)?;
    f.try_lock().context("topic is busy")?;
    Ok(TopicLock(f))
}

fn execute(
    root: &Path,
    action: &str,
    args: &Value,
    net: &mut dyn Fetch,
    deadline: Instant,
) -> Result<String> {
    let topic = if action == "chain" && args["topic"].as_str().is_none_or(|s| s.trim().is_empty()) {
        None
    } else {
        Some(resolve_topic_dir(root, args["topic"].as_str()).map_err(anyhow::Error::msg)?)
    };
    if let Some(path) = &topic {
        ensure!(!path.is_symlink(), "linked topic")
    }
    if action == "chain" {
        return chain::run(net, topic.as_deref(), args);
    }
    let dir = topic.context("missing topic")?;
    match action {
        "ingest" | "fetch" => documents::run(net, &dir, action, args, deadline),
        "watch_add" | "watch_list" | "watch_check" => watch::run(net, &dir, action, args),
        "digest" | "report" => reports::run(&dir, action, deadline),
        _ => bail!("unsupported research action"),
    }
}

pub(super) fn call(root: &Path, action: &str, args: &Value, seconds: u64) -> (u16, Value) {
    if (action != "chain" || args["topic"].as_str().is_some_and(|s| !s.trim().is_empty()))
        && let Err(e) = resolve_topic_dir(root, args["topic"].as_str())
    {
        return fail(&e);
    }
    if action == "fetch" && !field(args, "name").is_ok_and(valid_slug) {
        return fail("fetch requires a safe name slug");
    }
    if action == "chain"
        && (!matches!(
            args["mode"].as_str(),
            Some("find" | "refs" | "cites" | "author")
        ) || field(args, "target").is_err())
    {
        return fail("chain requires mode and target");
    }
    if matches!(action, "fetch" | "watch_add") && field(args, "url").is_err() {
        return fail("missing url");
    }
    if action == "ingest" && field(args, "file").is_err() {
        return fail("missing ingest file");
    }
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let result = execute(root, action, args, &mut net::Client { deadline }, deadline);
    let timed_out = Instant::now() >= deadline;
    let ok = result.is_ok() && !timed_out;
    let message = result.unwrap_or_else(|e| format!("research action failed: {e}"));
    let (clipped, truncated) = clip_utf8(&message, MAX_IMOZURU_OUTPUT_BYTES);
    (
        200,
        json!({"ok":ok,"result":{
            "script":action,"backend":"rust","end":if timed_out{"timed_out"}else{"exited"},
            "exit_code":if ok{0}else{1},"duration_ms":start.elapsed().as_millis(),
            "stdout":if ok{clipped}else{""},"stderr":if ok{""}else{clipped},
            "stdout_truncated":ok&&truncated,"stderr_truncated":!ok&&truncated
        }}),
    )
}

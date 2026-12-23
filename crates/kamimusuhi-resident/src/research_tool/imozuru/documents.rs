use super::*;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::process::Command;

pub(super) fn hash(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(64);
    for b in Sha256::digest(data) {
        write!(&mut output, "{b:02x}").unwrap();
    }
    output
}

/// Keep the original bytes as well as the line-addressable extract. HTML is
/// never executed or served. Skip scripts, invisible styles and navigation.
pub(super) fn plain(html: &str) -> String {
    use std::sync::LazyLock;
    static OMIT: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            "head", "script", "style", "noscript", "template", "svg", "nav",
        ]
        .iter()
        .map(|tag| Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).unwrap())
        .collect()
    });
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)</?(?:p|li|br|div|h[1-6]|tr|section|article|blockquote|pre|hr)\b[^>]*>")
            .unwrap()
    });
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->|</?[A-Za-z][^>]*>").unwrap());
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(?:#[xX]?[0-9A-Fa-f]+|[a-zA-Z0-9]+);").unwrap());
    let mut body = html.to_string();
    for r in OMIT.iter() {
        body = r.replace_all(&body, "\n").into_owned();
    }
    let lines = END.replace_all(&body, "\n");
    let text = TAG.replace_all(&lines, "");
    let text = ENTITY.replace_all(&text, |m: &regex::Captures<'_>| {
        quick_xml::escape::unescape(&m[0])
            .map(|s| s.into_owned())
            .unwrap_or_else(|_| m[0].to_owned())
    });
    text.lines()
        .map(one_line)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
fn pdf(data: &[u8], deadline: Instant) -> Result<String> {
    ensure!(data.starts_with(b"%PDF-"), "expected PDF signature");
    let mut temp = tempfile::NamedTempFile::new()?;
    temp.write_all(data)?;
    temp.flush()?;
    let mut cmd = if let Some(exe) = [
        "/usr/bin/pdftotext",
        "/opt/homebrew/bin/pdftotext",
        "/usr/local/bin/pdftotext",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
    {
        let mut cmd = Command::new(exe);
        cmd.args(["-enc", "UTF-8", "-layout"])
            .arg(temp.path())
            .arg("-");
        cmd
    } else {
        let exe = ["/usr/bin/gs", "/opt/homebrew/bin/gs", "/usr/local/bin/gs"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .context("PDF text extraction is unavailable")?;
        let mut cmd = Command::new(exe);
        cmd.args([
            "-dSAFER",
            "-dBATCH",
            "-dNOPAUSE",
            "-dPDFSTOPONERROR",
            "-q",
            "-sDEVICE=txtwrite",
            "-sOutputFile=-",
            "-f",
        ])
        .arg(temp.path());
        cmd
    };
    Ok(String::from_utf8(net::capture(
        &mut cmd, deadline, MAX_TEXT,
    )?)?)
}
struct Source {
    url: Option<Url>,
    bytes: Vec<u8>,
    ext: &'static str,
    contents: String,
}
impl Source {
    fn parse(url: Option<Url>, mime: &str, bytes: Vec<u8>, deadline: Instant) -> Result<Self> {
        ensure!(bytes.len() as u64 <= MAX_SOURCE, "source too large");
        let (ext, contents) = if bytes.starts_with(b"%PDF-") || mime == "application/pdf" {
            ("pdf", pdf(&bytes, deadline)?)
        } else {
            ensure!(
                bytes.len() as u64 <= MAX_TEXT && !bytes.contains(&0),
                "binary or oversized text"
            );
            let text = std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}');
            let start = text
                .trim_start()
                .chars()
                .take(64)
                .collect::<String>()
                .to_ascii_lowercase();
            if matches!(mime, "text/html" | "application/xhtml+xml")
                || start.starts_with("<!doctype html")
                || start.starts_with("<html")
            {
                ("html", plain(text))
            } else {
                ensure!(
                    matches!(
                        mime,
                        "text/plain" | "text/markdown" | "text/x-markdown" | ""
                    ),
                    "unsupported content type"
                );
                ("md", text.to_string())
            }
        };
        let n = contents.trim().chars().count();
        let cjk=contents.chars().filter(|c|matches!(*c,'\u{3040}'..='\u{30ff}'|'\u{3400}'..='\u{9fff}'|'\u{ac00}'..='\u{d7af}')).count();
        let min = if ext == "pdf" && cjk * 3 < n {
            3000
        } else {
            1000
        };
        ensure!(
            n >= min && contents.len() as u64 <= MAX_TEXT,
            "short, scanned or oversized source"
        );
        let sample = contents
            .chars()
            .take(4000)
            .collect::<String>()
            .to_lowercase();
        ensure!(
            ![
                "verify you are human",
                "please enable javascript and cookies",
                "access denied",
                "just a moment...",
                "checking your browser",
                "subscribe to continue",
                "sign in to continue",
                "ログインして続きを"
            ]
            .iter()
            .any(|s| sample.contains(s)),
            "access challenge or incomplete source"
        );
        ensure!(
            contents.chars().filter(|&c| c == '\u{fffd}').count() * 100 < n,
            "garbled text"
        );
        Ok(Self {
            url,
            bytes,
            ext,
            contents,
        })
    }
    fn persist(&self, dir: &Path, name: &str, entry: &mut Value) -> Result<String> {
        let out = dir.join("sources");
        folder(&out)?;
        let ext = if self.ext == "pdf" { "txt" } else { "md" };
        let mut saved = fresh(&out, name, ext)?;
        // Choose a basename unused by both the text and raw document.
        if self.ext != ext {
            let mut n = 1;
            while saved.with_extension(self.ext).try_exists()?
                || saved.with_extension(self.ext).is_symlink()
            {
                n += 1;
                ensure!(n <= 1000, "no unused filename");
                saved = fresh(&out, &format!("{name}-{n}"), ext)?;
            }
            let raw = saved.with_extension(self.ext);
            put(&raw, &self.bytes, false)?;
            entry["raw_file"] = json!(raw.file_name().and_then(|s| s.to_str()));
        }
        let body = if self.ext == ext {
            self.bytes.as_slice()
        } else {
            self.contents.as_bytes()
        };
        put(&saved, body, false)?;
        entry["file"] = json!(saved.file_name().and_then(|s| s.to_str()));
        entry["sha256"] = json!(hash(body));
        entry["raw_sha256"] = json!(hash(&self.bytes));
        if let Some(u) = &self.url
            && entry["url"] != u.as_str()
        {
            entry["resolved_url"] = json!(u.as_str());
        }
        let first = one_line(&self.contents.chars().take(140).collect::<String>());
        Ok(format!(
            "OK\t{name}\t{}\t{}\t{first}",
            saved.display(),
            self.contents.chars().count()
        ))
    }
}
fn acquire_url(
    net: &mut dyn Fetch,
    url: Url,
    no_fallback: bool,
    deadline: Instant,
) -> Result<Source> {
    let attempt = |fetcher: &mut dyn Fetch, u| -> Result<Source> {
        let data = fetcher.get(u)?;
        Source::parse(Some(data.url), &data.mime, data.bytes, deadline)
    };
    let result = attempt(net, url.clone());
    if !no_fallback
        && result.is_err()
        && url.host_str() == Some("arxiv.org")
        && let Some(id) = url.path().strip_prefix("/abs/")
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        return attempt(net, net::parse(&format!("https://arxiv.org/pdf/{id}"))?);
    }
    result
}
pub(super) fn run(
    net: &mut dyn Fetch,
    dir: &Path,
    action: &str,
    args: &Value,
    deadline: Instant,
) -> Result<String> {
    let local = if action == "ingest" {
        let input = Path::new(field(args, "file")?);
        let relative = if input.is_absolute() {
            input
                .strip_prefix(dir)
                .context("expected a path in the requested topic")?
        } else {
            input
        };
        let mut path = dir.to_owned();
        for part in relative.components() {
            let std::path::Component::Normal(part) = part else {
                bail!("invalid input component")
            };
            ensure!(
                !part.to_string_lossy().starts_with('.'),
                "hidden document path"
            );
            path.push(part);
            ensure!(!path.is_symlink(), "linked document path");
        }
        ensure!(path != dir, "missing document path");
        Some(path)
    } else {
        None
    };
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| local.as_ref()?.file_stem()?.to_str())
        .context("missing source name")?;
    ensure!(
        valid_slug(name) && !name.starts_with('.') && !name.chars().any(char::is_control),
        "invalid source name"
    );
    let url = args["url"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(net::parse)
        .transpose()?;
    let mut entry = json!({"url":url.as_ref().map_or("",Url::as_str),"name":name,"at":util::iso8601(util::unix_now()),"via":action});
    let acquired = if let Some(path) = local.as_ref() {
        (|| {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let mime = match ext.as_str() {
                "txt" | "md" => "text/plain",
                "html" | "htm" => "text/html",
                "pdf" => "application/pdf",
                _ => bail!("expected a PDF, HTML, Markdown or text source"),
            };
            Source::parse(url, mime, read(path, MAX_SOURCE)?, deadline)
        })()
    } else {
        acquire_url(
            net,
            url.context("URL required")?,
            args["no_fallback"] == true,
            deadline,
        )
    };
    let _lock = acquire(dir)?;
    let log = dir.join("fetch-log.jsonl");
    ensure_safe_file(&log)?;
    let result = acquired.and_then(|s| {
        ensure!(Instant::now() < deadline, "time limit");
        s.persist(dir, name, &mut entry)
    });
    match &result {
        Ok(_) => entry["status"] = json!("OK"),
        Err(e) => {
            entry["status"] = json!("FAIL");
            entry["reason"] = json!(one_line(&e.to_string()));
        }
    }
    append(&log, &entry.to_string())?;
    result
}

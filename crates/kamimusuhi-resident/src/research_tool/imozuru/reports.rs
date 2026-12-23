//! Validate every cited passage locally before emitting inert, standalone HTML.
//! Matching means textual correspondence, not proof of the associated claim.
use super::*;
use std::{collections::BTreeMap, fmt::Write as _};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn required<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}
fn value(data: &Value, key: &str) -> Result<String> {
    Ok(escape(required(data, key)?))
}
fn list<'a>(data: &'a Value, key: &str) -> Result<&'a [Value]> {
    match &data[key] {
        Value::Null => Ok(&[]),
        Value::Array(items) => Ok(items),
        _ => bail!("invalid {key} list"),
    }
}
fn matches_text(region: &str, quote: &str) -> bool {
    let body = one_line(region);
    let mut cursor = 0;
    for part in quote.split('…').map(one_line).filter(|s| !s.is_empty()) {
        let number = part.starts_with(char::is_numeric)
            || part
                .strip_prefix('.')
                .is_some_and(|s| s.starts_with(char::is_numeric));
        let found = body[cursor..]
            .match_indices(&part)
            .map(|(i, _)| cursor + i)
            .find(|&i| !number || !body[..i].trim_end().ends_with(['-', '–', '−', '－']));
        let Some(index) = found else { return false };
        cursor = index + part.len();
    }
    cursor != 0
}
fn source_name(name: &str) -> Result<&str> {
    ensure!(
        valid_slug(name) && !name.starts_with('.'),
        "invalid source filename"
    );
    Ok(name)
}
struct Evidence {
    dir: PathBuf,
    log: BTreeMap<String, Value>,
    sources: BTreeMap<String, String>,
    bytes: u64,
    deadline: Instant,
}
impl Evidence {
    fn new(dir: &Path, deadline: Instant) -> Result<Self> {
        let mut log = BTreeMap::new();
        for line in optional_text(&dir.join("fetch-log.jsonl"))?
            .lines()
            .filter(|s| !s.trim().is_empty())
        {
            let data: Value = serde_json::from_str(line)?;
            if data["status"] == "OK"
                && let Some(file) = data["file"].as_str()
            {
                log.insert(file.trim_start_matches("sources/").to_owned(), data);
            }
        }
        let dir = dir.join("sources");
        ensure!(!dir.is_symlink(), "linked sources directory");
        Ok(Self {
            dir,
            log,
            sources: BTreeMap::new(),
            bytes: 0,
            deadline,
        })
    }
    fn load(&mut self, file: &str) -> Result<&str> {
        ensure!(Instant::now() < self.deadline, "time limit");
        if !self.sources.contains_key(file) {
            let body = text(&self.dir.join(source_name(file)?))?;
            self.bytes += body.len() as u64;
            ensure!(self.bytes <= MAX_SOURCE, "source cache limit");
            if let Some(log) = self.log.get(file) {
                if let Some(sha) = log.get("sha256") {
                    ensure!(
                        sha == &documents::hash(body.as_bytes()),
                        "changed source {file}"
                    )
                }
                if let Some(raw) = log["raw_file"].as_str() {
                    let bytes = read(&self.dir.join(source_name(raw)?), MAX_SOURCE)?;
                    ensure!(
                        log["raw_sha256"] == documents::hash(&bytes),
                        "changed original for {file}"
                    );
                }
            }
            self.sources.insert(file.to_owned(), body);
        }
        Ok(&self.sources[file])
    }
    fn quote(&mut self, html: &mut String, q: &Value) -> Result<()> {
        let file = field(q, "file")?;
        let start = q["line"].as_u64().context("missing line")?;
        let end = if q["end"].is_null() {
            start
        } else {
            q["end"].as_u64().context("bad end")?
        };
        ensure!(
            start > 0 && end >= start && end <= MAX_TEXT && end - start < 256,
            "invalid line range"
        );
        let first = start.saturating_sub(3) as usize;
        let mut lines = self
            .load(file)?
            .lines()
            .skip(first)
            .take(end as usize + 2 - first);
        let mut region = String::new();
        for n in first + 1..=end as usize + 2 {
            let Some(line) = lines.next() else {
                ensure!(n as u64 > end, "line outside file");
                break;
            };
            ensure!(
                region.len() + line.len() <= 128 * 1024,
                "citation window too large"
            );
            writeln!(region, "{line}")?;
        }
        let quote = required(q, "text")?;
        ensure!(
            matches_text(&region, quote),
            "quotation mismatch in {file}, lines {start}–{end}"
        );
        write!(html, "<figure><blockquote>{}</blockquote>", escape(quote))?;
        for key in ["who", "ja", "context_note"] {
            if let Some(s) = q[key].as_str() {
                write!(html, "<p>{}</p>", escape(s))?
            }
        }
        write!(html, "<figcaption>{}　{start}–{end} 行", escape(file))?;
        let logged = self.log.get(file);
        if logged.is_none_or(|l| l["sha256"].is_null()) {
            html.push_str("　取得時のハッシュなし");
        }
        for (key, label) in [("url", "資料"), ("origin", "一次出典")] {
            if let Some(s) = q[key].as_str().or_else(|| logged?[key].as_str())
                && let Ok(url) = net::parse(s)
            {
                write!(
                    html,
                    "　<a rel=\"noreferrer noopener\" href=\"{}\">{label}</a>",
                    escape(url.as_str())
                )?;
            }
        }
        write!(
            html,
            "</figcaption><details><summary>前後の原文（{}行目から）</summary><pre>{}</pre></details></figure>",
            first + 1,
            escape(&region)
        )?;
        ensure!(html.len() as u64 <= MAX_TEXT, "report limit");
        Ok(())
    }
    fn quotes(&mut self, html: &mut String, data: &Value, needed: bool) -> Result<()> {
        let quotes = list(data, "quotes")?;
        ensure!(!needed || !quotes.is_empty(), "missing quotation");
        for q in quotes {
            self.quote(html, q)?
        }
        Ok(())
    }
    fn sentences(&mut self, html: &mut String, data: &Value, key: &str) -> Result<()> {
        let sentences = list(data, key)?;
        ensure!(!sentences.is_empty(), "missing {key}");
        for sentence in sentences {
            write!(html, "<p>{}</p>", value(sentence, "text")?)?;
            self.quotes(html, sentence, true)?;
        }
        Ok(())
    }
    fn digest(&mut self, html: &mut String, data: &Value) -> Result<()> {
        for (key, label) in [
            ("lv1", "はじめに"),
            ("lv2", "仕組み"),
            ("lv3", "詳しい検討"),
        ] {
            let level = &data["levels"][key];
            write!(html, "<section><h2>{label}</h2>")?;
            self.sentences(html, level, "summary")?;
            for (kind, title, body) in [
                ("terms", "term", "sentences"),
                ("answers", "claim", "sentences"),
                ("quiz", "q", "answer"),
            ] {
                for row in list(level, kind)? {
                    write!(html, "<h3>{}</h3>", value(row, title)?)?;
                    self.sentences(html, row, body)?;
                }
            }
            html.push_str("</section>");
        }
        if !list(data, "people_places")?.is_empty() {
            html.push_str("<h2>人物と媒体</h2>");
            self.sentences(html, data, "people_places")?;
        }
        Ok(())
    }
}
fn add_claims(ev: &mut Evidence, html: &mut String, data: &Value, report: bool) -> Result<()> {
    let claims = list(data, "claims")?;
    ensure!(!report || !claims.is_empty(), "missing claims");
    for claim in claims {
        let status = match required(claim, "status")? {
            "根拠あり" | "付いた" => "根拠あり",
            "一部のみ" | "一部だけ" => "一部のみ",
            "根拠なし" | "付かなかった" => "根拠なし",
            _ => bail!("invalid claim status"),
        };
        write!(
            html,
            "<section><h2>{}</h2><strong>{status}</strong>",
            value(claim, "claim")?
        )?;
        if let Some(note) = claim["note"].as_str() {
            write!(html, "<p>{}</p>", escape(note))?
        }
        ev.quotes(html, claim, report && status != "根拠なし")?;
        html.push_str("</section>");
    }
    for pair in list(data, "disagreements")? {
        write!(html, "<h2>見解の違い　{}</h2>", value(pair, "topic")?)?;
        ev.quotes(html, pair, true)?;
    }
    Ok(())
}
const HEAD: &str = r#"<!doctype html><html lang="ja"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<meta name="referrer" content="no-referrer">
<style>
body{font:1.02rem/1.85 system-ui;color:#192f3d;background:#fafaf7;margin:3rem auto;max-width:46rem;padding:0 5%;overflow-wrap:anywhere}
h1,h2,h3{line-height:1.45;text-wrap:pretty}h1{font-size:1.85rem}h2{font-size:1.3rem;margin-top:2rem}h3{font-size:1.1rem}
strong,a,summary{color:#136253}figure{background:white;margin:1.3rem 0;padding:1rem 1.3rem;border-left:3px solid #8bb0a5}
blockquote,pre{margin:0;white-space:pre-wrap}figcaption,details,footer{font-size:.87rem;color:#435663;margin-top:.8rem}
summary{cursor:pointer}footer{border-top:1px solid #b8cbc6;margin-top:3rem;padding-top:1rem}
</style>"#;
pub(super) fn run(dir: &Path, action: &str, deadline: Instant) -> Result<String> {
    let _lock = acquire(dir)?;
    let report = action == "report";
    let path = if report {
        "extracts.json"
    } else {
        "digest.json"
    };
    let data: Value = serde_json::from_str(&text(&dir.join(path))?)?;
    let mut ev = Evidence::new(dir, deadline)?;
    let title = value(&data, "title")?;
    let mut html = format!(
        "{HEAD}<title>{title}</title><main><h1>{title}</h1><p>{}</p>",
        value(&data, "question")?
    );
    if !report {
        ev.digest(&mut html, &data)?
    }
    add_claims(&mut ev, &mut html, &data, report)?;
    for (key, label) in [
        ("unresolved", "未解決の点"),
        ("unreached", "確認できなかった資料"),
    ] {
        let items = list(&data, key)?;
        if items.is_empty() {
            continue;
        }
        write!(html, "<h2>{label}</h2><ul>")?;
        for row in items {
            write!(
                html,
                "<li>{}</li>",
                escape(row.as_str().context("expected text")?)
            )?
        }
        html.push_str("</ul>");
    }
    write!(
        html,
        "<footer>調査を区切った理由　{}<p>引用は保存した資料と照合しています。各主張の妥当性は原文と合わせてご確認ください。</p></footer></main></html>",
        value(&data, "stopped")?
    )?;
    ensure!(
        html.len() as u64 <= MAX_TEXT && Instant::now() < deadline,
        "time or size limit"
    );
    let out = fresh(dir, action, "html")?;
    put(&out, html.as_bytes(), false)?;
    Ok(format!("OK\t{}\t{} files", out.display(), ev.sources.len()))
}

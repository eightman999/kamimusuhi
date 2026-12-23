//! On-demand feed checks only. Commit the report before advancing cursors.
use super::*;
use feed::Item;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

const HEADER: &str = "# 種類\t名前\tフィード\t元の URL\n";
type Seen = BTreeMap<String, Vec<String>>;
struct Row {
    kind: String,
    name: String,
    feed: Url,
}

fn known_feed(url: &Url) -> Option<(&'static str, Url)> {
    let fields = url.path().trim_matches('/').split('/').collect::<Vec<_>>();
    let (kind, suffix) = match (url.host_str()?, fields.as_slice()) {
        ("qiita.com", ["tags", _]) => ("qiita-tag", "feed"),
        ("zenn.dev", ["topics", _]) => ("zenn-topic", "feed"),
        ("qiita.com", [_]) => ("qiita-user", "feed"),
        ("zenn.dev", [_]) => ("zenn-user", "feed"),
        ("note.com", [_]) => ("note-user", "rss"),
        ("www.reddit.com" | "reddit.com" | "old.reddit.com", ["r", _]) => ("reddit", ".rss"),
        ("github.com", [_, _, "releases"]) => ("github", ""),
        _ => return None,
    };
    if fields.iter().any(|s| s.is_empty() || s.contains('.')) {
        return None;
    }
    let mut target = url.clone();
    target.set_query(None);
    let base = url.path().trim_end_matches('/');
    target.set_path(&if suffix.is_empty() {
        format!("{base}.atom")
    } else {
        format!("{base}/{suffix}")
    });
    Some((kind, target))
}
fn alternate(doc: &Document) -> Result<Url> {
    ensure!(
        doc.bytes.len() as u64 <= MAX_TEXT,
        "oversized discovery document"
    );
    let html = std::str::from_utf8(&doc.bytes)?;
    let link = Regex::new(r"(?is)<link\s+[^>]{1,2048}>")?;
    let attr = Regex::new(r#"(?i)\s(type|rel|href)\s*=\s*(?:"([^"]+)"|'([^']+)')"#)?;
    for m in link.find_iter(html).take(128) {
        let mut href = None;
        let mut feed = false;
        let mut alternate = false;
        for p in attr.captures_iter(m.as_str()) {
            let value = p
                .get(2)
                .or(p.get(3))
                .context("missing link attribute")?
                .as_str();
            match p[1].to_ascii_lowercase().as_str() {
                "type" => {
                    feed = matches!(
                        value.to_ascii_lowercase().as_str(),
                        "application/rss+xml" | "application/atom+xml"
                    )
                }
                "rel" => {
                    alternate = value
                        .split_whitespace()
                        .any(|x| x.eq_ignore_ascii_case("alternate"))
                }
                "href" => href = Some(value),
                _ => {}
            }
        }
        if feed
            && alternate
            && let Some(link) = href
        {
            let target = net::parse(doc.url.join(&quick_xml::escape::unescape(link)?)?.as_str())?;
            ensure!(
                doc.url.scheme() != "https" || target.scheme() == "https",
                "blocked feed downgrade"
            );
            return Ok(target);
        }
    }
    bail!("no feed discovered")
}
fn discover(net: &mut dyn Fetch, url: Url) -> Result<(&'static str, Url, Vec<Item>)> {
    let (mut kind, target) = known_feed(&url).unwrap_or(("feed", url));
    let mut doc = net.get(target)?;
    if matches!(&doc.mime[..], "text/html" | "application/xhtml+xml") {
        doc = net.get(alternate(&doc)?)?;
        kind = "site";
    }
    let items = feed::parse(&doc)?;
    Ok((kind, doc.url, items))
}
fn parse_rows(value: &str) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    let mut feeds = BTreeSet::new();
    for line in value
        .lines()
        .filter(|s| !s.trim().is_empty() && !s.starts_with('#'))
    {
        let mut cells = line.split('\t');
        let kind = cells.next().context("missing kind")?.to_string();
        let name = cells.next().context("missing label")?.to_string();
        let feed = net::parse(cells.next().context("missing feed URL")?)?;
        if feeds.insert(feed.clone()) {
            rows.push(Row { kind, name, feed })
        }
    }
    ensure!(rows.len() <= 128, "too many feeds");
    Ok(rows)
}

fn add(
    net: &mut dyn Fetch,
    watch: &Path,
    previous: &str,
    rows: &[Row],
    args: &Value,
) -> Result<String> {
    let source = net::parse(field(args, "url")?)?;
    let (kind, feed, items) = discover(net, source.clone())?;
    if rows.iter().any(|r| r.feed == feed) {
        return Ok(format!("登録済み　{feed}"));
    }
    let name = if args["name"].is_null() {
        feed.host_str().context("no host")?
    } else {
        field(args, "name")?
    };
    ensure!(
        name.len() <= 240 && rows.len() < 128,
        "name or feed limit exceeded"
    );
    let mut data = previous.to_owned();
    if data.is_empty() {
        data.push_str(HEADER)
    } else if !data.ends_with('\n') {
        data.push('\n')
    }
    data.push_str(&format!("{kind}\t{name}\t{feed}\t{source}\n"));
    put(watch, data.as_bytes(), true)?;
    Ok(format!("登録　{name}　{feed}　{} 件", items.len()))
}
fn md(text: &str) -> String {
    let mut out = String::new();
    for ch in one_line(text).chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\')
        }
        out.push(ch)
    }
    out
}
fn line(i: &Item) -> String {
    let day = i.date.map_or_else(
        || "日付なし".to_string(),
        |s| util::iso8601(s)[..10].to_owned(),
    );
    let link = i.link.replace('(', "%28").replace(')', "%29");
    format!("{day} [{}]({link})", md(&i.title))
}
fn check(net: &mut dyn Fetch, dir: &Path, rows: Vec<Row>, args: &Value) -> Result<String> {
    ensure!(!rows.is_empty(), "no feeds registered");
    let state_file = dir.join("watch-state.json");
    let existing = optional_text(&state_file)?;
    let mut seen: Seen = if existing.is_empty() {
        Seen::new()
    } else {
        serde_json::from_str(&existing)?
    };
    let days = args["days"].as_u64().unwrap_or(14).clamp(1, 90);
    let now = util::unix_now();
    let cutoff = now.saturating_sub(86400 * days);
    let mut report = format!("# 新着確認　{}\n\n", util::iso8601(now));
    let mut count = 0;
    let mut failed = 0;
    for row in &rows {
        report.push_str(&format!("## {}（{}）\n\n", md(&row.name), md(&row.kind)));
        let got = match net.get(row.feed.clone()).and_then(|doc| feed::parse(&doc)) {
            Ok(items) => items,
            Err(e) => {
                failed += 1;
                report.push_str(&format!("- 取得失敗　{}\n\n", md(&e.to_string())));
                continue;
            }
        };
        let past = seen.entry(row.feed.to_string()).or_default();
        let first = args["fresh"] == true || past.is_empty();
        let before = count;
        for i in &got {
            let new = if first {
                i.date.is_some_and(|d| d >= cutoff)
            } else {
                !past.contains(&i.link)
            };
            if !new {
                continue;
            }
            count += 1;
            report.push_str(&format!("- {}\n", line(i)));
            if !i.lead.is_empty() {
                report.push_str(&format!("  > {}\n", md(&i.lead)))
            }
        }
        if before == count {
            if let Some(i) = got.first() {
                report.push_str(&format!("- 新着なし。最新　{}\n", line(i)))
            } else {
                report.push_str("- 記事なし\n")
            }
        }
        report.push('\n');
        ensure!(report.len() as u64 <= MAX_TEXT, "watch report limit");
        let mut unique = BTreeSet::new();
        *past = got
            .into_iter()
            .map(|i| i.link)
            .chain(past.drain(..))
            .filter(|s| unique.insert(s.clone()))
            .take(500)
            .collect();
    }
    let out = dir.join("watch");
    let data = serde_json::to_vec_pretty(&seen)?;
    ensure!(data.len() as u64 <= MAX_TEXT, "watch state limit");
    folder(&out)?;
    let path = fresh(&out, &util::file_stamp(now), "md")?;
    put(&path, report.as_bytes(), false)?;
    if failed < rows.len() {
        put(&state_file, &data, true)?;
    }
    let result = format!(
        "新着 {count} 件　取得失敗 {failed} 件　{}\n{report}",
        path.display()
    );
    if failed > 0 {
        bail!("{result}")
    }
    Ok(result)
}
pub(super) fn run(net: &mut dyn Fetch, dir: &Path, action: &str, args: &Value) -> Result<String> {
    let _lock = acquire(dir)?;
    let file = dir.join("watch.tsv");
    let previous = optional_text(&file)?;
    let rows = parse_rows(&previous)?;
    match action {
        "watch_add" => add(net, &file, &previous, &rows, args),
        "watch_list" => Ok(previous),
        "watch_check" => check(net, dir, rows, args),
        _ => bail!("unknown watch action"),
    }
}
